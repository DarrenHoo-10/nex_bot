package com.nexorai.nexbot.core

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MultipartBody
import javax.crypto.Cipher
import javax.crypto.spec.SecretKeySpec
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.util.Base64
import java.io.File
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.concurrent.TimeUnit

/** The bundled workspace can call only the signed-in Core's API, never a supplied host. */
class WorkspaceTransport(
    private val origin: String,
    private val token: () -> String?,
    private val http: OkHttpClient = CoreClient.defaultHttp(),
    private val storageGeneration: () -> Long = { 0L },
    private val expectedStorageGeneration: Long = storageGeneration(),
) {
    data class Reply(val status: Int, val body: ByteArray, val contentType: String = "")
    data class MediaStream(
        val status: Int,
        val contentType: String,
        val headers: Map<String, String>,
        val stream: InputStream,
    )
    private data class Asset(val reply: Reply, val etag: String?, val expires: Long)
    private val assets = LinkedHashMap<String, Asset>(16, 0.75f, true)
    private var assetToken: String? = null

    @Synchronized fun clearAssets() {
        assets.clear()
        assetToken = null
    }

    private val longHttp by lazy { http.newBuilder().callTimeout(120, TimeUnit.SECONDS).readTimeout(120, TimeUnit.SECONDS).build() }

    // The renderer cannot supply a destination. Only native code consumes the
    // signed form returned by the authenticated Core for this upload.
    private val uploadHttp by lazy {
        OkHttpClient.Builder().followRedirects(false).followSslRedirects(false)
            .callTimeout(120, TimeUnit.SECONDS).writeTimeout(120, TimeUnit.SECONDS).readTimeout(60, TimeUnit.SECONDS).build()
    }

    private fun uploadLarge(url: HttpUrl, bytes: ByteArray, isMedia: Boolean, bearer: String): Reply? {
        val key = url.queryParameter("key") ?: throw IOException("找不到会话")
        val prepare = buildJsonObject {
            put("key", key)
            put("name", url.queryParameter("name")?.ifBlank { "file" } ?: "file")
            put("kind", if (isMedia) "images" else "attach")
            put("size", bytes.size)
        }
        val response = coreRequest("/api/cli-agents/uploads/prepare", "POST", prepare.toString(), bearer)
        if (token() != bearer) throw IOException("登录已失效")
        if (response.status == 404) {
            val error = runCatching { Json.parseToJsonElement(response.body.decodeToString()).jsonObject }.getOrNull()
            if (error?.containsKey("code") != true) return null // Core predates signed uploads.
        }
        if (response.status != 200) return response
        val plan = Json.parseToJsonElement(response.body.decodeToString()).jsonObject
        if (plan["mode"]?.jsonPrimitive?.content == "core") return null
        val objectUrl = plan.getValue("objectUrl").jsonPrimitive.content
        require(plan.getValue("mode").jsonPrimitive.content == "oss" && ossObject.matches(objectUrl)) { "附件上传地址无效" }
        val target = objectUrl.toHttpUrl()
        val fields = plan.getValue("fields").jsonObject
        require(target.encodedPath == "/" + fields.getValue("key").jsonPrimitive.content) { "附件地址不匹配" }
        val secret = Base64.getDecoder().decode(plan.getValue("fileKey").jsonPrimitive.content)
        require(secret.size == 32)
        val encrypted = ByteArray(bytes.size + 2 * 28)
        fun seal(start: Int, count: Int, offset: Int) {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, SecretKeySpec(secret, "AES"))
            require(cipher.iv.size == 12)
            cipher.iv.copyInto(encrypted, offset)
            require(cipher.doFinal(bytes, start, count, encrypted, offset + 12) == count + 16)
        }
        // Core verifies just the first record. The receiving device verifies both.
        seal(0, 4096, 0)
        seal(4096, bytes.size - 4096, 4096 + 28)
        val form = MultipartBody.Builder().setType(MultipartBody.FORM)
        for ((name, value) in fields) form.addFormDataPart(name, value.jsonPrimitive.content)
        form.addFormDataPart("file", "upload.enc", encrypted.toRequestBody("application/octet-stream".toMediaType()))
        val upload = Request.Builder().url("https://" + target.host + "/").post(form.build()).build()
        if (token() != bearer) throw IOException("登录已失效")
        uploadHttp.newCall(upload).execute().use { if (!it.isSuccessful) throw IOException("附件上传失败，请重试") }
        val complete = buildJsonObject {
            put("key", key)
            put("ticket", plan.getValue("ticket").jsonPrimitive.content)
            put("objectUrl", objectUrl)
        }
        return coreRequest("/api/cli-agents/uploads/complete", "POST", complete.toString(), bearer)
    }

    fun request(path: String, method: String, body: String): Reply = coreRequest(path, method, body, null)

    private fun coreRequest(path: String, method: String, body: String, expectedToken: String?): Reply {
        validate(path, method)
        require(body.length <= 36 * 1024 * 1024) { "请求过大" }
        val bearer = token()?.takeIf { it.isNotBlank() } ?: throw IOException("登录已失效")
        if (expectedToken != null && bearer != expectedToken) throw IOException("登录已失效")
        val route = path.substringBefore('?')
        val query = path.substringAfter('?', "")
        val preview = method == "GET" && isAttachmentPreview(route, query)
        val avatar = method == "GET" && isGroupAvatar(route, query)
        val botAvatar = method == "GET" && isBotAvatar(route)
        val cliPreview = method == "GET" && isCliImagePreview(route, query)
        val now = System.currentTimeMillis()
        val old = if (preview || avatar) synchronized(this) {
            if (assetToken != bearer) { assets.clear(); assetToken = bearer }
            assets[path]?.takeIf { it.expires > now }
        } else null
        if (avatar && old != null) return old.reply
        val builder = Request.Builder().url(origin.trimEnd('/') + path).header("Authorization", "Bearer $bearer")
        if (preview && old?.etag != null) builder.header("If-None-Match", old.etag)
        when {
            method == "GET" -> builder.get()
            method == "PUT" -> builder.put(body.toRequestBody("application/json; charset=utf-8".toMediaType()))
            method == "PATCH" -> builder.patch(body.toRequestBody("application/json; charset=utf-8".toMediaType()))
            method == "DELETE" -> builder.delete(body.takeIf { it.isNotEmpty() }?.toRequestBody("application/json; charset=utf-8".toMediaType()))
            route == "/api/cli-agents/images" || route == "/api/cli-agents/attach" -> {
                val isMedia = route == "/api/cli-agents/images"
                val maxBytes = if (isMedia) 25 * 1024 * 1024 else 8 * 1024 * 1024
                val message = if (isMedia) "视频不能超过 25 MB" else "附件不能超过 8 MB"
                require(body.length <= ((maxBytes + 2) / 3) * 4) { message }
                val bytes = Base64.getDecoder().decode(body)
                require(bytes.size in 1..maxBytes) { message }
                if (bytes.size > 1024 * 1024) {
                    uploadLarge(builder.build().url, bytes, isMedia, bearer)?.let { return it }
                }
                builder.post(bytes.toRequestBody("application/octet-stream".toMediaType()))
            }
            else -> builder.post(body.toRequestBody("application/json; charset=utf-8".toMediaType()))
        }
        val client = when (route) {
            "/api/cli-agents/uploads/complete" -> longHttp.newBuilder().callTimeout(210, TimeUnit.SECONDS).readTimeout(210, TimeUnit.SECONDS).build()
            "/api/cli-agents/harnesses/install",
            "/api/cli-agents/harnesses/upgrade" -> longHttp.newBuilder().callTimeout(325, TimeUnit.SECONDS).readTimeout(325, TimeUnit.SECONDS).build()
            "/api/cli-agents/send", "/api/cli-agents/sessions/switch-account" -> longHttp.newBuilder().callTimeout(180, TimeUnit.SECONDS).readTimeout(180, TimeUnit.SECONDS).build()
            else -> if (usesLongTimeout(route, query.ifEmpty { null }, method)) longHttp else http
        }
        client.newCall(builder.build()).execute().use { response ->
            if ((preview || avatar || botAvatar || cliPreview || isFileRaw(route) || route == "/api/preview") && token() != bearer) throw IOException("登录已失效")
            if (preview && response.code == 304 && old != null) return old.reply
            val source = response.body?.source() ?: return Reply(response.code, ByteArray(0))
            val limit = 32L * 1024 * 1024
            if (source.request(limit + 1)) throw IOException("响应过大")
            val reply = Reply(response.code, source.readByteArray(), response.header("Content-Type").orEmpty())
            if ((preview || avatar) && reply.status == 200 && reply.body.size <= 1024 * 1024 && reply.contentType.startsWith("image/")) {
                synchronized(this) {
                    if (assetToken == bearer) {
                        assets[path] = Asset(reply, response.header("ETag"), now + 300_000)
                        if (assets.size > 16) assets.remove(assets.keys.first())
                    }
                }
            }
            return reply
        }
    }

    /** Streams authenticated image/video bytes with Range support directly to WebView without buffering large videos. */
    fun streamMedia(path: String, rangeHeader: String? = null): MediaStream {
        validate(path, "GET")
        val bearer = token()?.takeIf { it.isNotBlank() } ?: throw IOException("登录已失效")
        val builder = Request.Builder().url(origin.trimEnd('/') + path).header("Authorization", "Bearer $bearer").get()
        if (!rangeHeader.isNullOrBlank()) builder.header("Range", rangeHeader)
        val response = longHttp.newCall(builder.build()).execute()
        if (token() != bearer) {
            response.close()
            throw IOException("登录已失效")
        }
        val body = response.body
        if (body == null) {
            val status = response.code
            val contentType = response.header("Content-Type").orEmpty()
            response.close()
            return MediaStream(status, contentType, emptyMap(), java.io.ByteArrayInputStream(ByteArray(0)))
        }
        val headers = linkedMapOf<String, String>(
            "Cache-Control" to "no-store",
            "X-Content-Type-Options" to "nosniff",
        )
        for (name in listOf("Accept-Ranges", "Content-Range", "Content-Length", "Content-Disposition", "ETag")) {
            response.header(name)?.let { headers[name] = it }
        }
        val closingStream = object : FilterInputStream(body.byteStream()) {
            override fun close() {
                try { super.close() } finally { response.close() }
            }
        }
        return MediaStream(response.code, response.header("Content-Type").orEmpty(), headers, closingStream)
    }

    /** A NexAgent file for the viewer, or a file of a sandboxed page preview, with Core's own
     * security headers (the page's CSP sandbox must reach the WebView unchanged). */
    fun streamFile(path: String): MediaStream {
        val route = path.substringBefore('?')
        require(isCliSite(route) || isFileRaw(route)) { "不支持的请求地址" }
        val bearer = token()?.takeIf { it.isNotBlank() } ?: throw IOException("登录已失效")
        val response = longHttp.newCall(Request.Builder().url(origin.trimEnd('/') + path).header("Authorization", "Bearer $bearer").get().build()).execute()
        if (token() != bearer) {
            response.close()
            throw IOException("登录已失效")
        }
        val body = response.body
        val headers = linkedMapOf("Cache-Control" to "no-store", "X-Content-Type-Options" to "nosniff")
        for (name in listOf("Content-Security-Policy", "Access-Control-Allow-Origin", "Cross-Origin-Resource-Policy", "Referrer-Policy", "Content-Disposition", "Content-Length")) {
            response.header(name)?.let { headers[name] = it }
        }
        if (body == null) {
            val status = response.code
            response.close()
            return MediaStream(status, "text/plain", headers, java.io.ByteArrayInputStream(ByteArray(0)))
        }
        val closingStream = object : FilterInputStream(body.byteStream()) {
            override fun close() {
                try { super.close() } finally { response.close() }
            }
        }
        return MediaStream(response.code, response.header("Content-Type").orEmpty(), headers, closingStream)
    }

    private fun isStorageGenerationCurrent(expectedGeneration: Long = expectedStorageGeneration): Boolean =
        storageGeneration() == expectedGeneration && token()?.isNotBlank() == true

    private fun writeCacheFile(
        directory: File,
        prefix: String,
        fileName: String,
        bytes: ByteArray,
        expectedGeneration: Long = expectedStorageGeneration,
    ) {
        if (!isStorageGenerationCurrent(expectedGeneration)) return
        val target = File(directory, fileName)
        runCatching {
            if (!isStorageGenerationCurrent(expectedGeneration)) return
            directory.mkdirs()
            if (!isStorageGenerationCurrent(expectedGeneration)) return
            val tmp = File.createTempFile(prefix, ".tmp", directory)
            try {
                tmp.writeBytes(bytes)
                if (!isStorageGenerationCurrent(expectedGeneration)) return
                Files.move(tmp.toPath(), target.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
                if (!isStorageGenerationCurrent(expectedGeneration)) {
                    target.delete()
                }
            } finally {
                tmp.delete()
            }
        }
    }

    /** Returns an already cached image preview without touching the network. */
    fun cachedImageOnly(path: String, directory: File): Reply? {
        val cli = isCliImage(path)
        if (!cli && !attachmentPreview.matches(path)) return null
        val bearer = token()?.takeIf { it.isNotBlank() } ?: throw IOException("登录已失效")
        if (storageGeneration() != expectedStorageGeneration) throw IOException("登录已失效")
        val id = (if (cli) "cli-" else "chat-") + path.substringAfterLast('/')
        for ((mime, ext) in imageTypes) {
            val cached = File(directory, "$id.$ext")
            if (cached.isFile) {
                val bytes = cached.readBytes()
                if (token() != bearer || storageGeneration() != expectedStorageGeneration) throw IOException("登录已失效")
                return Reply(200, bytes, mime)
            }
        }
        return null
    }

    fun saveCachedImage(
        path: String,
        directory: File,
        mime: String,
        bytes: ByteArray,
        expectedGeneration: Long = expectedStorageGeneration,
    ) {
        val ext = imageTypes[mime.substringBefore(';').trim()] ?: return
        if (bytes.isEmpty() || bytes.size > 2 * 1024 * 1024) return
        val id = (if (isCliImage(path)) "cli-" else "chat-") + path.substringAfterLast('/')
        writeCacheFile(directory, "image-", "$id.$ext", bytes, expectedGeneration)
    }

    /** The WebView's synthetic origin already isolates this directory by account and server. */
    fun imagePreview(path: String, directory: File): Reply {
        val cli = isCliImage(path)
        require(cli || attachmentPreview.matches(path))
        val bearer = token()?.takeIf { it.isNotBlank() } ?: throw IOException("登录已失效")
        fun checkSession() {
            if (token() != bearer || storageGeneration() != expectedStorageGeneration) throw IOException("登录已失效")
        }
        checkSession()
        val id = (if (cli) "cli-" else "chat-") + path.substringAfterLast('/')
        for ((mime, ext) in imageTypes) {
            val cached = File(directory, "$id.$ext")
            if (cached.isFile) {
                val bytes = cached.readBytes()
                checkSession()
                return Reply(200, bytes, mime)
            }
        }
        val query = if (cli) "preview=1" else "preview=1&compact=1"
        val reply = request("$path?$query", "GET", "")
        checkSession()
        val ext = imageTypes[reply.contentType.substringBefore(';')]
        if (reply.status != 200 || ext == null || reply.body.isEmpty()) throw IOException("图片加载失败")
        writeCacheFile(directory, "image-", "$id.$ext", reply.body)
        return reply
    }

    /** Custom assistant avatar cached in the account-scoped WebView image directory (immutable id). */
    fun botAvatar(path: String, directory: File): Reply {
        require(isBotAvatar(path))
        val bearer = token()?.takeIf { it.isNotBlank() } ?: throw IOException("登录已失效")
        fun checkSession() {
            if (token() != bearer || storageGeneration() != expectedStorageGeneration) throw IOException("登录已失效")
        }
        checkSession()
        val id = "avatar-" + path.substringAfterLast('/')
        for ((mime, ext) in imageTypes) {
            val cached = File(directory, "$id.$ext")
            if (cached.isFile) {
                val bytes = cached.readBytes()
                checkSession()
                return Reply(200, bytes, mime)
            }
        }
        val reply = request(path, "GET", "")
        checkSession()
        val ext = imageTypes[reply.contentType.substringBefore(';').trim()]
        if (reply.status != 200 || ext == null || reply.body.isEmpty() || reply.body.size > 10 * 1024 * 1024) {
            throw IOException("头像加载失败")
        }
        writeCacheFile(directory, "avatar-", "$id.$ext", reply.body)
        return reply
    }

    companion object {
        private val ossObject = Regex("""https://[a-z0-9-]+\.oss-[a-z0-9-]+\.aliyuncs\.com/nexbot/attachments/v1/[a-f0-9]{64}/[a-f0-9-]+\.enc""")
        private val longCliRoutes = setOf(
            "/api/cli-agents/uploads/complete",
            "/api/cli-agents/harnesses/install",
            "/api/cli-agents/harnesses/upgrade",
            "/api/cli-agents/sessions/switch-account",
            "/api/cli-agents/sessions/delete",
            "/api/cli-agents/models",
            "/api/cli-agents/accounts/probe",
            "/api/cli-agents/start",
            "/api/cli-agents/continue",
            "/api/cli-agents/send",
            "/api/cli-agents/regenerate",
            "/api/cli-agents/steer-waiting",
            "/api/cli-agents/queue/steer",
            "/api/cli-agents/translate",
            "/api/cli-agents/attach",
            "/api/cli-agents/git",
            "/api/cli-agents/dirs",
            "/api/cli-agents/items",
            "/api/cli-agents/file",
            "/api/cli-agents/file/site",
        )
        fun usesLongTimeout(route: String, query: String?, method: String) =
            (method == "GET" && (isCliImage(route) || attachmentPreview.matches(route) || isBotAvatar(route) || isFileRaw(route) || route == "/api/preview")) ||
                route == "/api/attachments" || route == "/api/attachments/archive" || route == "/api/bots/avatars" ||
                route == "/api/cli-agents/images" || route == "/api/account/delete" || route == "/api/external-bots/wake" || route in longCliRoutes
        private val imageTypes = mapOf("image/png" to "png", "image/jpeg" to "jpg", "image/webp" to "webp", "image/gif" to "gif")
        private val cliImagePath = Regex("^/api/cli-agents/images/[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$")
        fun isCliImage(path: String) = cliImagePath.matches(path)
        /** A sandboxed NexAgent page preview: the token in the path is its credential; segments stay percent-encoded. */
        fun isCliSite(encodedPath: String) = encodedPath.startsWith("/api/cli-agents/site/") && !encodedPath.contains("..") &&
            !encodedPath.contains('\\') && !encodedPath.contains("//") && encodedPath.none { it.code < 32 }
        fun isFileRaw(path: String) = path == "/api/cli-agents/file/raw" || path == "/api/preview/raw"
        private val botAvatarPath = Regex("^/api/bots/avatars/[A-Za-z0-9_-]{8,64}$")
        fun isBotAvatar(path: String) = botAvatarPath.matches(path)
        private val attachmentPreview = Regex("^/api/attachments/[a-zA-Z0-9-]+$")
        fun isCliImagePreview(path: String, query: String?) = (query.isNullOrEmpty() || query == "preview=1") && isCliImage(path)
        /** Core-served image previews, fetched with the native token for <img> tags. */
        fun isCompactAttachment(path: String, query: String?) = attachmentPreview.matches(path) && query == "preview=1&compact=1"
        fun isAttachmentPreview(path: String, query: String?) = attachmentPreview.matches(path) && query == "preview=1"
        private val groupAvatarQuery = Regex("^id=[a-zA-Z0-9-]+&chat=[a-zA-Z0-9_-]+&v=[a-f0-9]{16}$")
        fun isGroupAvatar(path: String, query: String?) = path == "/api/feishu/group-avatar" && query != null && groupAvatarQuery.matches(query)
        /** PATCH and DELETE exist only for editing and removing one secret item from the settings page. */
        private val secretItemRoute = Regex("^/api/secrets/sec_[a-z2-7]{12}$")
        fun validate(path: String, method: String) {
            require(method in setOf("GET", "POST", "PUT", "PATCH", "DELETE")) { "不支持的请求方法" }
            require(method !in setOf("PATCH", "DELETE") || secretItemRoute.matches(path.substringBefore('?'))) { "不支持的请求方法" }
            require(path.startsWith("/api/") && !path.contains('\\') && !path.contains('#') && !path.any { it.code < 32 }) { "不支持的请求地址" }
            val route = path.substringBefore('?')
            require(!route.contains('%') && !route.contains("..") && !route.contains("//") && !route.contains("/./") && route == route.trim()) { "不支持的请求地址" }
            require(route !in setOf("/api/session", "/api/auth/start", "/api/auth/respond", "/api/auth/refresh", "/api/devices/phone")) { "登录和手机连接由客户端管理" }
        }
    }
}
