package com.nexorai.nexbot.core

import java.security.MessageDigest
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener

fun phoneDigest(value: String): String = MessageDigest.getInstance("SHA-256")
    .digest(value.toByteArray()).joinToString("") { "%02x".format(it) }

private fun JsonObject.string(key: String) = getValue(key).jsonPrimitive.content
private fun JsonObject.number(key: String) = getValue(key).jsonPrimitive.long

internal data class PhoneCall(val taskId: String, val args: JsonObject)

internal fun phoneArguments(frame: JsonObject, deviceId: String, version: Long, now: Long): PhoneCall {
    val raw = frame.string("canonicalEnvelope")
    val envelope = CoreJson.parseToJsonElement(raw).jsonObject
    val args = envelope.getValue("arguments").jsonObject
    require(phoneDigest(raw) == frame.string("argumentHash") && envelope.string("callId") == frame.string("callId"))
    require(envelope.number("version") == 1L && envelope.string("targetId") == deviceId && args.string("deviceId") == deviceId)
    require(args == frame["args"] && "secretMaterial" !in frame && envelope.string("capability") == args.string("action"))
    require(args.string("action") in setOf("device.info", "device.phone") && frame.number("localPolicyVersion") == version)
    val expires = frame.number("leaseExpiresAt")
    require(frame.number("leaseSeq") == 1L && frame.number("leaseMs") in 1L..30_000L)
    require(expires > now && expires - now <= frame.number("leaseMs") + 5_000 && frame.number("deadlineAt") >= expires)
    return PhoneCall(envelope.string("taskId").also { require(it.isNotBlank()) }, args)
}

/** One authenticated grant, independent of the workspace WebView and foreground SSE stream.
 * Core journals calls before delivery. A reconnect can request a receipt, never replay a gesture. */
class PhoneLink(
    private val origin: String,
    private val version: Long,
    private val identity: JsonObject,
    private val execute: suspend (String, JsonObject, () -> Unit) -> JsonObject,
    private val review: suspend (String) -> Unit,
) {
    private val http = CoreClient.defaultHttp().newBuilder().pingInterval(15, TimeUnit.SECONDS).build()
    private var binding: String? = null
    private val seen = mutableMapOf<String, Long>()
    // Core permits only one unsettled call per phone. Never journal UI text or images on disk.
    private var receipt: JsonObject? = null

    private fun result(id: String, digest: String, value: JsonObject) = buildJsonObject {
        put("type", "result"); put("callId", id); put("argumentHash", digest)
        put("result", value); put("resultHash", phoneDigest(value.toString())); put("failed", "error" in value)
    }

    suspend fun connect(ticket: JsonObject, connected: () -> Unit) = coroutineScope {
        val deviceId = ticket.string("deviceId")
        val key = ticket.string("coreId") + ":" + deviceId
        check(binding == null || binding == key)
        binding = key
        val connection = coroutineContext.job
        val messages = Channel<String>(16)
        val request = Request.Builder().url("$origin/dcp/v1/connect")
            .header("Authorization", "Bearer ${ticket.string("token")}").build()
        val socket = http.newWebSocket(request, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                webSocket.send(buildJsonObject {
                    put("type", "hello"); put("platform", "android"); put("phone", true)
                    put("exec", false); put("policyVersion", version); put("identity", identity)
                }.toString())
            }
            override fun onMessage(webSocket: WebSocket, text: String) {
                if (text.length > 64_000 || messages.trySend(text).isFailure) connection.cancel()
            }
            // Discard queued frames and dismiss any confirmation even if the message loop is waiting for review.
            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) { connection.cancel() }
            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) { connection.cancel() }
        })
        var active: Job? = null
        var activeId: String? = null
        var activeHash: String? = null
        var activeOperation = ""
        var dispatched = false
        suspend fun send(message: JsonObject) {
            receipt = message
            val wire = withContext(Dispatchers.Default) { message.toString() }
            check(socket.send(wire))
        }
        suspend fun settle(id: String, digest: String, operation: String) {
            if (activeId == id) {
                require(activeHash == digest)
                active?.cancelAndJoin()
            }
            receipt?.takeIf { it.string("callId") == id }?.let {
                require(it.string("argumentHash") == digest)
                send(it)
                return
            }
            val read = operation in setOf("info", "list_apps", "get_state", "screenshot")
            val notStarted = activeId == id && !dispatched
            if (!read && !notStarted) review(operation)
            send(result(id, digest, buildJsonObject {
                put("error", when {
                    read -> "未收到手机读取结果"
                    notStarted -> "手机操作已取消，未执行"
                    else -> "手机操作已中断，用户已核对，未重试原操作。"
                })
                put("reconciled", true)
                put("outcome", if (notStarted && !read) "confirmed_not_executed" else "confirmed_stopped")
            }))
        }
        try {
            val first = withTimeoutOrNull(15_000) { messages.receive() } ?: error("手机连接超时")
            val bound = CoreJson.parseToJsonElement(first).jsonObject
            check(bound.string("type") == "bound" && bound.string("deviceId") == deviceId && bound.string("coreId") == ticket.string("coreId"))
            val clockOffset = bound.number("serverTime") - System.currentTimeMillis()
            connected()
            for (raw in messages) {
                ensureActive()
                val frame = CoreJson.parseToJsonElement(raw).jsonObject
                when (frame.string("type")) {
                    "ack" -> if (receipt?.string("callId") == frame.string("callId") && receipt?.string("resultHash") == frame.string("resultHash")) receipt = null
                    "cancel" -> if (activeId == frame.string("callId")) settle(frame.string("callId"), frame.string("argumentHash"), activeOperation)
                    "reconcile" -> for (item in frame.getValue("calls").jsonArray) {
                        val call = item.jsonObject
                        settle(call.string("id"), call.string("argument_hash"), call["operation"]?.jsonPrimitive?.content ?: activeOperation)
                    }
                    "call" -> {
                        val id = frame.string("callId")
                        val digest = frame.string("argumentHash")
                        if (active?.isActive == true && activeId == id && activeHash == digest) continue
                        check(active?.isActive != true)
                        val now = System.currentTimeMillis() + clockOffset
                        seen.entries.removeAll { it.value <= now }
                        if (id in seen) {
                            receipt?.takeIf { it.string("callId") == id && it.string("argumentHash") == digest }?.let { send(it) }
                            continue
                        }
                        val call = try {
                            phoneArguments(frame, deviceId, version, now)
                        } catch (_: Exception) {
                            send(result(id, digest, buildJsonObject { put("error", "手机请求无效或已过期，未执行") }))
                            continue
                        }
                        check(seen.size < 1024)
                        seen[id] = frame.number("leaseExpiresAt")
                        activeId = id
                        activeHash = digest
                        activeOperation = if (call.args.string("action") == "device.info") "info" else call.args.string("operation")
                        dispatched = false
                        active = launch {
                            val value = try {
                                withTimeoutOrNull(minOf(75_000L, frame.number("deadlineAt") - now)) {
                                    if (call.args.string("action") == "device.info") identity
                                    else execute(call.taskId, call.args) { dispatched = true }
                                } ?: buildJsonObject { put("error", "手机操作超时，请核实页面，不要重复执行") }
                            } catch (cancelled: CancellationException) {
                                throw cancelled
                            } catch (failure: PhoneRefusal) {
                                buildJsonObject { put("error", failure.message) }
                            } catch (_: Exception) {
                                buildJsonObject { put("error", "手机操作失败，请核实页面和授权") }
                            }
                            send(withContext(Dispatchers.Default) { result(id, digest, value) })
                        }
                    }
                    else -> error("不支持的手机连接消息")
                }
            }
        } finally {
            messages.cancel()
            active?.cancel()
            socket.cancel()
        }
    }
}

/** Only deliberate user-facing refusals may cross the wire, never platform exception text. */
class PhoneRefusal(message: String) : Exception(message)
