package com.nexorai.nexbot.core

import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class PhoneLinkTest {
    private fun request(action: String = "device.phone"): JsonObject {
        val args = buildJsonObject {
            put("action", action); put("deviceId", "phone-1"); put("operation", "get_state")
        }
        val envelope = buildJsonObject {
            put("version", 1); put("callId", "c"); put("taskId", "t"); put("targetId", "phone-1")
            put("capability", action); put("arguments", args)
        }.toString()
        return buildJsonObject {
            put("callId", "c"); put("canonicalEnvelope", envelope); put("argumentHash", phoneDigest(envelope))
            put("localPolicyVersion", 7); put("leaseSeq", 1); put("leaseMs", 30_000)
            put("leaseExpiresAt", 31_000); put("deadlineAt", 121_000); put("args", args)
        }
    }

    @Test fun `binds actions to task device digest policy and lease`() {
        val frame = request()
        val call = phoneArguments(frame, "phone-1", 7, 1_000)
        assertEquals("t", call.taskId)
        assertEquals(frame["args"], call.args)
        assertFailsWith<IllegalArgumentException> { phoneArguments(frame, "phone-2", 7, 1_000) }
        assertFailsWith<IllegalArgumentException> { phoneArguments(frame, "phone-1", 8, 1_000) }
        assertFailsWith<IllegalArgumentException> { phoneArguments(frame, "phone-1", 7, 31_000) }
        assertFailsWith<IllegalArgumentException> { phoneArguments(request("device.exec"), "phone-1", 7, 1_000) }
        for ((key, value) in mapOf("callId" to JsonPrimitive("other"), "argumentHash" to JsonPrimitive("forged"),
            "leaseMs" to JsonPrimitive(0), "args" to JsonObject(emptyMap()), "secretMaterial" to JsonPrimitive("blocked"))) {
            assertFailsWith<IllegalArgumentException>(key) {
                phoneArguments(JsonObject(frame + (key to value)), "phone-1", 7, 1_000)
            }
        }
    }
}
