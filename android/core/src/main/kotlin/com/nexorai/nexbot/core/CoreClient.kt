package com.nexorai.nexbot.core

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.KSerializer
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.add
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import java.io.IOException
import java.util.ArrayDeque
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** A refusal or failure the person can read, plus the HTTP status that caused it. */
class CoreException(
    val status: Int,
    override val message: String,
    val code: String? = null,
) : Exception(message)

/**
 * The phone's whole view of one Core.
 *
 * One instance per saved connection. The bearer is held here and never
 * persisted by this class; the caller owns storage (Keystore-backed on
 * Android) and hands it back with [useToken].
 *
 * Every call is bounded by a 15-second timeout and does not follow redirects,
 * so a token cannot be walked to another host. The one unbounded exchange is
 * [events]: a live SSE response is open until the stream or the caller ends it.
 */
class CoreClient(
    origin: String,
    private val http: OkHttpClient = defaultHttp(),
) {
    val origin: String = origin.trimEnd('/')

    @Volatile
    var token: String? = null
        private set

    private val jsonMedia = "application/json; charset=utf-8".toMediaType()

    fun useToken(value: String?) {
        token = value
    }

    // ---- identity --------------------------------------------------------

    suspend fun identity(): IdentityInfo = get("/api/client/identity", IdentityInfo.serializer())

    /** Asks Core whether [email] should sign in with a password or create a new account (sending a code). */
    suspend fun continueEmail(email: String): EmailContinueResult {
        val response = execute("POST", "/api/auth/email/continue", jsonBody("email" to email), bearer = null)
        val body = decode(response, JsonObject.serializer())
        return try {
            withContext(Dispatchers.Default) {
                require(response.code == 200)
                val returnedEmail = body["email"]?.jsonPrimitive?.contentOrNull?.trim().orEmpty().ifEmpty { email.trim() }
                when (body["status"]?.jsonPrimitive?.contentOrNull) {
                    "login" -> EmailContinueResult.Login(email = returnedEmail)
                    "register" -> {
                        val resend = body["resendAfterSeconds"]?.jsonPrimitive?.intOrNull?.takeIf { it > 0 } ?: 60
                        EmailContinueResult.Register(email = returnedEmail, resendAfterSeconds = resend)
                    }
                    else -> error("unexpected email continue status")
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            throw CoreException(response.code, "服务器返回了无法解析的数据")
        }
    }

    suspend fun requestRegistrationCode(email: String) {
        val response = execute("POST", "/api/auth/register/code", jsonBody("email" to email), bearer = null)
        if (response.code != 202 || decode(response, JsonObject.serializer())["status"] != JsonPrimitive("accepted")) {
            throw CoreException(response.code, "服务器返回了无效的注册结果")
        }
    }

    /** Creates an email account with auto-login enabled; never sends or modifies the current bearer here. */
    suspend fun registerEmail(
        email: String,
        code: String,
        password: String,
        passwordConfirm: String,
        name: String,
        clientInstanceId: String? = null,
    ): EmailRegisterResult {
        val payload = jsonBody(
            "email" to email,
            "code" to code,
            "password" to password,
            "passwordConfirm" to passwordConfirm,
            "autoLogin" to true,
            "name" to name,
            "clientInstanceId" to clientInstanceId,
        )
        val response = execute("POST", "/api/auth/register", payload, bearer = null)
        val body = decode(response, JsonObject.serializer())
        return try {
            withContext(Dispatchers.Default) {
                require(response.code == 201)
                require(body["status"]?.jsonPrimitive?.contentOrNull == "registered")
                val autoLoginFailed = body["autoLoginFailed"]?.jsonPrimitive?.booleanOrNull == true
                val hasToken = !body["token"]?.jsonPrimitive?.contentOrNull.isNullOrBlank()
                if (autoLoginFailed || !hasToken) {
                    EmailRegisterResult.AutoLoginFailed
                } else {
                    val session = CoreJson.decodeFromJsonElement(SessionInfo.serializer(), body).also {
                        require(it.token.isNotBlank() && it.sessionId.isNotBlank())
                    }
                    val needsNickname = body["needsNickname"]?.jsonPrimitive?.booleanOrNull ?: true
                    EmailRegisterResult.SignedIn(session = session, needsNickname = needsNickname)
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            throw CoreException(response.code, "服务器返回了无效的注册结果")
        }
    }

    suspend fun startLogin(account: String, name: String, clientInstanceId: String? = null): LoginTransaction = post(
        "/api/auth/start",
        jsonBody("account" to account, "name" to name, "clientInstanceId" to clientInstanceId),
        LoginTransaction.serializer(),
        bearer = null,
    )

    suspend fun respondLogin(transaction: LoginTransaction, password: String): SessionInfo = post(
        "/api/auth/respond",
        jsonBody(
            "transactionId" to transaction.transactionId,
            "bindingToken" to transaction.bindingToken,
            "stepId" to transaction.stepId,
            "password" to password,
        ),
        SessionInfo.serializer(),
        bearer = null,
    )

    /** Texts a login code to [phone]. Verification may lead to an account choice. */
    suspend fun startSmsLogin(phone: String, name: String, clientInstanceId: String? = null): LoginTransaction = post(
        "/api/auth/start",
        jsonBody("method" to "sms", "account" to phone, "name" to name, "clientInstanceId" to clientInstanceId),
        LoginTransaction.serializer(),
        bearer = null,
    )

    /** A wrong code is a 401 and leaves the transaction open for another try. */
    suspend fun respondSmsLogin(transaction: LoginTransaction, code: String): LoginResult {
        val body = jsonBody(
            "transactionId" to transaction.transactionId,
            "bindingToken" to transaction.bindingToken,
            "stepId" to transaction.stepId,
            "code" to code,
        )
        return decodeLogin(execute("POST", "/api/auth/respond", body, null))
    }

    suspend fun linkAccount(step: AccountChoice, email: String, password: String): SessionInfo =
        respondChoice(step, "link", "email" to email, "password" to password)

    suspend fun registerAccount(step: AccountChoice): SessionInfo = respondChoice(step, "register")

    private suspend fun respondChoice(step: AccountChoice, choice: String, vararg credentials: Pair<String, String>): SessionInfo = post(
        "/api/auth/respond",
        jsonBody(
            "transactionId" to step.transactionId,
            "bindingToken" to step.bindingToken,
            "stepId" to step.stepId,
            "choice" to choice,
            *credentials,
        ),
        SessionInfo.serializer(),
        bearer = null,
    )

    /**
     * Opens a Google or Apple login in the system browser. `appReturn` makes
     * Core's last page send the browser to `nexbot://auth/complete`, which only
     * brings the app back; the session itself comes from [pollLogin].
     */
    suspend fun startBrowserLogin(provider: String, name: String, clientInstanceId: String? = null): BrowserLoginTransaction = post(
        "/api/auth/start",
        jsonBody(
            "method" to "browser",
            "provider" to provider,
            "name" to name,
            "clientInstanceId" to clientInstanceId,
            "appReturn" to true,
        ),
        BrowserLoginTransaction.serializer(),
        bearer = null,
    )

    /** Only HTTP 202 keeps polling. A session or an account decision ends the browser wait. */
    suspend fun pollLogin(login: BrowserLoginTransaction): LoginResult? {
        val response = execute(
            "POST",
            "/api/auth/poll",
            jsonBody("transactionId" to login.transactionId, "bindingToken" to login.bindingToken),
            null,
        )
        if (response.code == 202) return null
        return decodeLogin(response)
    }

    private suspend fun decodeLogin(response: RawHttpResponse): LoginResult {
        val status = response.code
        val body = decode(response, JsonObject.serializer())
        return try {
            withContext(Dispatchers.Default) {
                if (body["status"]?.jsonPrimitive?.contentOrNull == "choose_account") {
                    require(status == 200)
                    CoreJson.decodeFromJsonElement(AccountChoice.serializer(), body).also {
                        require(it.provider in setOf("phone", "google", "apple"))
                        require(it.transactionId.isNotBlank() && it.bindingToken.isNotBlank() && it.stepId.isNotBlank())
                    }
                } else {
                    CoreJson.decodeFromJsonElement(SessionInfo.serializer(), body).also { require(it.token.isNotBlank()) }
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            throw CoreException(status, "服务器返回了无法解析的数据")
        }
    }

    /** Re-verify a saved token on a cold start. The caller compares `coreId` to the saved one. */
    suspend fun resume(savedToken: String): ResumedSession = post(
        "/api/session",
        jsonBody("token" to savedToken),
        ResumedSession.serializer(),
        bearer = null,
    )

    suspend fun logout() {
        post("/api/auth/logout", EMPTY_BODY, OkReply.serializer())
    }

    /**
     * Trade the current bearer for a fresh one without a password. The old
     * token dies here, which is why the new one is kept on success only.
     */
    suspend fun refresh(): SessionInfo {
        val session = post("/api/auth/refresh", EMPTY_BODY, SessionInfo.serializer())
        token = session.token
        return session
    }

    suspend fun clients(): ClientSessions = get("/api/clients", ClientSessions.serializer())

    /** Single-use DCP ticket, kept separate from the UI transport and never persisted. */
    suspend fun phoneTicket(): JsonObject = post("/api/devices/phone", EMPTY_BODY, JsonObject.serializer())

    suspend fun revokeSession(sessionId: String) {
        post("/api/clients/revoke", jsonBody("sessionId" to sessionId), OkReply.serializer())
    }

    // ---- state and messages ---------------------------------------------

    /**
     * The whole client snapshot. [summary] asks Core for the same document
     * without memory bodies or the finished-work journal — the shape a phone
     * polls. An older Core ignores the parameter and answers with the full
     * document; `CoreState.view` is then null and the caller keeps working.
     */
    suspend fun state(summary: Boolean): CoreState = get(
        if (summary) "/api/state?view=summary" else "/api/state",
        CoreState.serializer(),
    )

    suspend fun workspaceStatus(): CoreState = get("/api/state?view=workspace&page=tasks", CoreState.serializer())

    suspend fun messages(botId: String, after: Long? = null, before: Long? = null, at: Long = System.currentTimeMillis()): MessageFeed {
        require(after == null || before == null) { "after and before are exclusive" }
        require(after == null || after >= 0) { "after must not be negative" }
        require(before == null || before > 0) { "before must be positive" }
        val params = buildMap {
            put("bot", botId)
            put("view", "window")
            put("at", at.toString())
            if (after != null) put("after", after.toString())
            else put("before", (before ?: 9_007_199_254_740_991L).toString())
        }
        return get(withQuery("/api/agents/messages", params), MessageFeed.serializer())
    }

    suspend fun send(
        botId: String,
        text: String,
        clientId: String,
        attachments: List<String> = emptyList(),
    ): SendReceipt {
        val body = buildJsonObject {
            put("botId", botId)
            put("text", text)
            put("clientId", clientId)
            put("attachments", buildJsonArray { attachments.forEach { add(it) } })
        }
        val encoded = withContext(Dispatchers.Default) {
            CoreJson.encodeToString(JsonObject.serializer(), body)
        }
        return post("/api/agents/input", encoded, SendReceipt.serializer())
    }

    suspend fun uploadAttachment(botId: String, name: String, data: String): UploadedAttachment = post(
        "/api/attachments",
        jsonBody("botId" to botId, "name" to name, "data" to data),
        UploadedAttachment.serializer(),
    )

    suspend fun setApprovalMode(botId: String, mode: String, version: Long) {
        post("/api/bots/approval-mode", jsonBody("id" to botId, "mode" to mode, "version" to version), OkReply.serializer())
    }

    /**
     * The Agent's next message opens a new conversation episode. Core refuses
     * while the conversation is still working; that refusal is thrown as is.
     */
    suspend fun newTopic(botId: String): Boolean =
        post("/api/agents/topic", jsonBody("botId" to botId), TopicReply.serializer()).marked

    /** Download an already-sent attachment; the bearer is added like any call. */
    suspend fun download(path: String): ByteArray {
        require(path.startsWith("/api/attachments/")) { "not an attachment path" }
        return executeCall(buildRequest("GET", path, null, token)) { response ->
            if (!response.isSuccessful) {
                throw error(response.code, response.body?.string().orEmpty())
            }
            response.body?.bytes() ?: ByteArray(0)
        }
    }

    suspend fun markRead(botId: String, seq: Long) {
        post("/api/agents/read", jsonBody("botId" to botId, "seq" to seq), OkReply.serializer())
    }

    suspend fun decide(approvalId: String, argumentHash: String, allow: Boolean) {
        post(
            "/api/approvals",
            jsonBody("id" to approvalId, "hash" to argumentHash, "allow" to allow, "remember" to false),
            OkReply.serializer(),
        )
    }

    /** One-shot CLI permission answer from a notification action (`always` is never sent). */
    suspend fun cliAnswer(requestId: String, allow: Boolean) {
        post(
            "/api/cli-agents/answer",
            jsonBody("id" to requestId, "decision" to if (allow) "allow" else "deny"),
            JsonObject.serializer(),
        )
    }

    /** Plain message reply to an Agent session from a notification RemoteInput action. */
    suspend fun cliSend(
        sessionKey: String,
        text: String,
        clientMessageId: String,
        requestId: String,
    ) {
        post(
            "/api/cli-agents/send",
            jsonBody(
                "key" to sessionKey,
                "text" to text,
                "delivery" to "send",
                "clientMessageId" to clientMessageId,
                "requestId" to requestId,
            ),
            JsonObject.serializer(),
        )
    }

    suspend fun cancel(taskId: String) {
        post("/api/cancel", jsonBody("taskId" to taskId), OkReply.serializer())
    }

    suspend fun resumeTask(taskId: String) {
        post("/api/resume", jsonBody("taskId" to taskId), OkReply.serializer())
    }

    suspend fun setRoutineEnabled(id: String, version: Long, enabled: Boolean) {
        post(
            "/api/routines/toggle",
            jsonBody("id" to id, "version" to version, "enabled" to enabled),
            OkReply.serializer(),
        )
    }

    suspend fun runRoutine(id: String, clientId: String) {
        post("/api/routines/run", jsonBody("id" to id, "clientId" to clientId), OkReply.serializer())
    }

    // ---- the live stream -------------------------------------------------

    /**
     * Open `/api/events` once per connection.
     *
     * `lastEventId` is the cursor of the newest folded frame, so a reconnect
     * that Core can still replay misses nothing. A frame's `reset` flag (or a
     * `revoked` frame) is the caller's signal to rebuild its snapshot; this
     * class does not decide policy.
     *
     * The flow completes when the server ends the response and fails on a
     * transport error, except when the collector cancelled it.
     */
    fun events(lastEventId: String? = null, query: String = ""): Flow<LiveFrame> = callbackFlow {
        require(query.isEmpty() || query.startsWith("?"))
        val bearer = token
        val request = Request.Builder()
            .url(origin + "/api/events" + query)
            .apply {
                if (!lastEventId.isNullOrEmpty()) header("Last-Event-ID", lastEventId)
                if (!bearer.isNullOrEmpty()) header("Authorization", "Bearer $bearer")
            }
            .get()
            .build()
        // Streaming needs no read timeout; a half-open socket is detected by
        // the caller with Core's 15-second heartbeats.
        val streamingHttp = http.newBuilder()
            .readTimeout(0, TimeUnit.MILLISECONDS)
            .callTimeout(0, TimeUnit.MILLISECONDS)
            .build()
        val call = streamingHttp.newCall(request)
        val worker = launch(Dispatchers.IO) {
            val pending = ArrayDeque<LiveFrame>()
            try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        this@callbackFlow.close(error(response.code, response.body?.string().orEmpty()))
                        return@use
                    }
                    val source = response.body?.source()
                    if (source == null) {
                        this@callbackFlow.close()
                        return@use
                    }
                    val parser = SseParser { frame -> pending.addLast(frame.toLiveFrame()) }
                    val buffer = ByteArray(8192)
                    while (!source.exhausted()) {
                        val read = source.read(buffer)
                        if (read == -1) break
                        parser.feed(buffer, read)
                        while (pending.isNotEmpty()) send(pending.removeFirst())
                    }
                    parser.finish()
                    while (pending.isNotEmpty()) send(pending.removeFirst())
                    this@callbackFlow.close()
                }
            } catch (failure: IOException) {
                if (!call.isCanceled()) this@callbackFlow.close(failure)
            }
        }
        awaitClose {
            call.cancel()
            worker.cancel()
        }
    }

    // ---- plumbing --------------------------------------------------------

    private suspend fun <T> get(path: String, serializer: KSerializer<T>): T =
        decode(execute("GET", path, null, token), serializer)

    private suspend fun <T> post(
        path: String,
        body: String,
        serializer: KSerializer<T>,
        bearer: String? = token,
    ): T = decode(execute("POST", path, body, bearer), serializer)

    private data class RawHttpResponse(
        val code: Int,
        val body: String,
    )

    private fun buildRequest(method: String, path: String, body: String?, bearer: String?): Request {
        val url = if (path.startsWith("http")) path else origin + path
        val builder = Request.Builder().url(url)
        if (bearer != null) builder.header("Authorization", "Bearer $bearer")
        if (method == "GET") builder.get() else builder.post((body ?: EMPTY_BODY).toRequestBody(jsonMedia))
        return builder.build()
    }

    /** Executes, reads, and closes the HTTP [Response] on OkHttp's worker thread and cancels the call immediately on coroutine cancellation. */
    private suspend fun <T> executeCall(request: Request, read: (Response) -> T): T =
        suspendCancellableCoroutine { continuation ->
            val call = http.newCall(request)
            continuation.invokeOnCancellation { call.cancel() }
            call.enqueue(object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    if (continuation.isActive) continuation.resumeWithException(e)
                }

                override fun onResponse(call: Call, response: Response) {
                    try {
                        val value = response.use(read)
                        if (continuation.isActive) continuation.resume(value)
                    } catch (failure: Throwable) {
                        if (continuation.isActive) continuation.resumeWithException(failure)
                    }
                }
            })
        }

    private suspend fun execute(method: String, path: String, body: String?, bearer: String?): RawHttpResponse =
        executeCall(buildRequest(method, path, body, bearer)) { response ->
            val text = response.body?.string().orEmpty()
            if (!response.isSuccessful) {
                throw error(response.code, text)
            }
            RawHttpResponse(code = response.code, body = text)
        }

    private suspend fun <T> decode(response: RawHttpResponse, serializer: KSerializer<T>): T {
        val status = response.code
        val text = response.body
        return try {
            withContext(Dispatchers.Default) { CoreJson.decodeFromString(serializer, text) }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            throw CoreException(status, "服务器返回了无法解析的数据")
        }
    }

    /** Must be called on a background dispatcher (IO/Default). */
    private fun error(status: Int, text: String): CoreException {
        val parsed = runCatching { CoreJson.parseToJsonElement(text).jsonObject }.getOrNull()
        val message = runCatching { parsed?.get("error")?.jsonPrimitive?.contentOrNull }.getOrNull()
        val code = runCatching { parsed?.get("code")?.jsonPrimitive?.contentOrNull }.getOrNull()
        return CoreException(status, message ?: "请求失败（$status）", code)
    }

    private fun withQuery(path: String, params: Map<String, String>): String {
        if (params.isEmpty()) return path
        val builder = (origin + path).toHttpUrl().newBuilder()
        for ((key, value) in params) builder.addQueryParameter(key, value)
        return builder.build().toString()
    }

    private suspend fun jsonBody(vararg fields: Pair<String, Any?>): String = withContext(Dispatchers.Default) {
        val payload = buildJsonObject {
            for ((key, value) in fields) {
                put(
                    key,
                    when (value) {
                        null -> JsonNull
                        is Boolean -> JsonPrimitive(value)
                        is Number -> JsonPrimitive(value)
                        else -> JsonPrimitive(value.toString())
                    },
                )
            }
        }
        CoreJson.encodeToString(JsonObject.serializer(), payload)
    }

    companion object {
        private const val EMPTY_BODY = "{}"

        fun defaultHttp(): OkHttpClient = OkHttpClient.Builder()
            .callTimeout(15, TimeUnit.SECONDS)
            .connectTimeout(10, TimeUnit.SECONDS)
            .readTimeout(15, TimeUnit.SECONDS)
            .retryOnConnectionFailure(false)
            .followRedirects(false)
            .followSslRedirects(false)
            .build()
    }
}
