package com.nexorai.nexbot.core

import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import java.io.IOException

class WorkspaceTransportTest {
    @Test fun `bridge rejects remote urls traversal and credential endpoints`() {
        for (path in listOf("https://elsewhere.test/api/state", "//elsewhere/api/state", "/api/../secret", "/api/%2e%2e/secret", "/api/a\\b", "/api/session", "/api/auth/respond", "/api/auth/refresh",
            "/api/devices/phone", "/api/devices/phone?x=1", "/api/./devices/phone", "/api/devices/phone ")) {
            assertFailsWith<IllegalArgumentException>(path) { WorkspaceTransport.validate(path, "POST") }
        }
        assertFailsWith<IllegalArgumentException> { WorkspaceTransport.validate("/api/state", "DELETE") }
        assertFailsWith<IllegalArgumentException> { WorkspaceTransport.validate("/api/todos/t1", "PATCH") }
        assertFailsWith<IllegalArgumentException> { WorkspaceTransport.validate("/api/secrets", "DELETE") }
        // PATCH and DELETE only for one secret item (settings page edit and delete)
        WorkspaceTransport.validate("/api/secrets/sec_abcdefgh2345?expectedVersion=3", "DELETE")
        WorkspaceTransport.validate("/api/secrets/sec_abcdefgh2345", "PATCH")
        WorkspaceTransport.validate("/api/agents/messages?bot=a%2Fb", "GET")
    }
    @Test fun `only core image previews are served to the page`() {
        assertTrue(WorkspaceTransport.isAttachmentPreview("/api/attachments/0a1b-2c", "preview=1"))
        assertFalse(WorkspaceTransport.isAttachmentPreview("/api/attachments/0a1b-2c", null))
        assertFalse(WorkspaceTransport.isAttachmentPreview("/api/attachments/0a1b-2c/link", "preview=1"))
    }
    @Test fun `NexAgent images upload raw bytes and use a private preview route`() {
        val image = "/api/cli-agents/images/12345678-0000-4000-8000-000000000000"
        assertTrue(WorkspaceTransport.isCliImagePreview(image, null))
        assertTrue(WorkspaceTransport.isCliImagePreview(image, "preview=1"))
        assertFalse(WorkspaceTransport.isCliImagePreview(image, "ticket=temporary"))
        assertFalse(WorkspaceTransport.isCliImagePreview("$image/other", null))
        MockWebServer().use { server ->
            val client = WorkspaceTransport(server.url("/").toString(), { "fixture" })
            server.enqueue(MockResponse().setBody("{}"))
            val path = "/api/cli-agents/images?key=device%3Aclaude%3Asession"
            assertEquals(200, client.request(path, "POST", "iVBORw==").status)
            val request = server.takeRequest()
            assertEquals(path, request.path)
            assertEquals("Bearer fixture", request.getHeader("Authorization"))
            assertEquals("application/octet-stream", request.getHeader("Content-Type"))
            assertEquals("89504e47", request.body.readByteString().hex())
            server.enqueue(MockResponse().setBody("{\"path\":\"/tmp/notes.txt\"}"))
            val attachPath = "/api/cli-agents/attach?key=device%3Aclaude%3Asession&name=notes.txt"
            assertEquals(200, client.request(attachPath, "POST", "aGk=").status)
            val attachReq = server.takeRequest()
            assertEquals(attachPath, attachReq.path)
            assertEquals("application/octet-stream", attachReq.getHeader("Content-Type"))
            assertEquals("hi", attachReq.body.readUtf8())
        }
    }
    @Test fun `attachment threshold and fallback stay inside the native bridge`() {
        MockWebServer().use { server ->
            val transport = WorkspaceTransport(server.url("/").toString(), { "fixture" })
            val path = "/api/cli-agents/attach?key=dev%3Aagy%3Atest&name=file.bin"
            val limit = 1024 * 1024
            val small = java.util.Base64.getEncoder().encodeToString(ByteArray(limit))
            server.enqueue(MockResponse().setBody("{}"))
            assertEquals(200, transport.request(path, "POST", small).status)
            assertEquals(path, server.takeRequest().path)
            val large = java.util.Base64.getEncoder().encodeToString(ByteArray(limit + 1))
            server.enqueue(MockResponse().setBody("""{"mode":"core"}"""))
            server.enqueue(MockResponse().setBody("{}"))
            assertEquals(200, transport.request(path, "POST", large).status)
            val prepare = server.takeRequest()
            assertEquals("/api/cli-agents/uploads/prepare", prepare.path)
            assertTrue(prepare.bodySize < 512)
            assertEquals((limit + 1).toLong(), server.takeRequest().bodySize)
            server.enqueue(MockResponse().setBody("""{"mode":"oss","objectUrl":"https://other.invalid/file"}"""))
            assertFailsWith<IllegalArgumentException> { transport.request(path, "POST", large) }
            assertEquals(4, server.requestCount)
        }
    }

    @Test fun `a second viewer uses the private disk copy and logout blocks cache access`() {
        val directory = java.nio.file.Files.createTempDirectory("cli-history").toFile()
        try {
            MockWebServer().use { server ->
                var token: String? = "fixture"
                val origin = server.url("/").toString()
                val path = "/api/cli-agents/images/12345678-0000-4000-8000-000000000000"
                server.enqueue(MockResponse().setHeader("Content-Type", "image/webp").setBody("preview"))
                assertEquals("preview", WorkspaceTransport(origin, { token }).imagePreview(path, directory).body.decodeToString())
                val reopened = WorkspaceTransport(origin, { token })
                assertEquals("preview", reopened.imagePreview(path, directory).body.decodeToString())
                token = null
                assertFailsWith<IOException> { reopened.imagePreview(path, directory) }
                assertEquals(1, server.requestCount)
            }
        } finally { directory.deleteRecursively() }
    }
    @Test fun `requests use current native token and preserve server error statuses`() {
        MockWebServer().use { server ->
            var token: String? = "fixture-one"
            val client = WorkspaceTransport(server.url("/").toString(), { token })
            server.enqueue(MockResponse().setResponseCode(409).setBody("{\"error\":\"版本冲突\"}"))
            val reply = client.request("/api/config", "POST", "{\"contextWindow\":256000}")
            assertEquals(409, reply.status)
            val request = server.takeRequest()
            assertEquals("Bearer fixture-one", request.getHeader("Authorization"))
            assertEquals("{\"contextWindow\":256000}", request.body.readUtf8())
            token = "fixture-two"
            server.enqueue(MockResponse().setBody("{}"))
            client.request("/api/state", "GET", "")
            assertEquals("Bearer fixture-two", server.takeRequest().getHeader("Authorization"))
            token = null
            assertFailsWith<IOException> { client.request("/api/state", "GET", "") }
            assertEquals(2, server.requestCount)
        }
    }
    @Test fun `long-running cli-agents endpoints use the extended timeout`() {
        for (route in listOf("/api/cli-agents/start", "/api/cli-agents/continue", "/api/cli-agents/send", "/api/cli-agents/regenerate", "/api/cli-agents/steer-waiting", "/api/cli-agents/translate", "/api/cli-agents/git", "/api/cli-agents/dirs", "/api/cli-agents/items", "/api/cli-agents/images", "/api/bots/avatars", "/api/account/delete", "/api/external-bots/wake")) {
            assertTrue(WorkspaceTransport.usesLongTimeout(route, null, "POST"), route)
        }
        assertTrue(WorkspaceTransport.usesLongTimeout("/api/bots/avatars/12345678-0000-4000-8000-000000000000", null, "GET"))
        assertFalse(WorkspaceTransport.usesLongTimeout("/api/state", null, "GET"))
    }
    @Test fun `custom assistant avatars validate path and cache per account`() {
        val valid = "/api/bots/avatars/12345678-0000-4000-8000-000000000000"
        assertTrue(WorkspaceTransport.isBotAvatar(valid))
        assertFalse(WorkspaceTransport.isBotAvatar("/api/bots/avatars/short"))
        assertFalse(WorkspaceTransport.isBotAvatar("$valid/extra"))
        val directory = java.nio.file.Files.createTempDirectory("bot-avatars").toFile()
        try {
            MockWebServer().use { server ->
                var token: String? = "fixture"
                val origin = server.url("/").toString()
                server.enqueue(MockResponse().setHeader("Content-Type", "image/png").setBody("avatar-bytes"))
                assertEquals("avatar-bytes", WorkspaceTransport(origin, { token }).botAvatar(valid, directory).body.decodeToString())
                assertEquals("avatar-bytes", WorkspaceTransport(origin, { token }).botAvatar(valid, directory).body.decodeToString())
                token = null
                assertFailsWith<IOException> { WorkspaceTransport(origin, { token }).botAvatar(valid, directory) }
                assertEquals(1, server.requestCount)
            }
        } finally { directory.deleteRecursively() }
    }
    @Test fun `PUT requests forward json bodies for settings endpoints`() {
        MockWebServer().use { server ->
            val client = WorkspaceTransport(server.url("/").toString(), { "fixture" })
            server.enqueue(MockResponse().setBody("{\"settings\":{\"dispatchMode\":\"auto\"}}"))
            val body = "{\"settings\":{\"dispatchMode\":\"auto\"}}"
            assertEquals(200, client.request("/api/cli-agents/team-settings", "PUT", body).status)
            val request = server.takeRequest()
            assertEquals("PUT", request.method)
            assertEquals("/api/cli-agents/team-settings", request.path)
            assertEquals("Bearer fixture", request.getHeader("Authorization"))
            assertTrue(request.getHeader("Content-Type").orEmpty().startsWith("application/json"))
            assertEquals(body, request.body.readUtf8())
        }
    }
    @Test fun `redirect never forwards bearer to another origin`() {
        MockWebServer().use { server ->
            MockWebServer().use { destination ->
                server.enqueue(MockResponse().setResponseCode(302).setHeader("Location", destination.url("/stolen")))
                val client = WorkspaceTransport(server.url("/").toString(), { "fixture" })
                assertEquals(302, client.request("/api/state", "GET", "").status)
                assertEquals(0, destination.requestCount)
            }
        }
    }
    @Test fun `stale storageGeneration never recreates deleted cache directory or deletes newer files`() {
        val root = java.nio.file.Files.createTempDirectory("cli-gen-guard").toFile()
        val directory = java.io.File(root, "cli-images/ns-1")
        try {
            MockWebServer().use { server ->
                var generation = 1L
                val origin = server.url("/").toString()
                val path = "/api/cli-agents/images/12345678-0000-4000-8000-000000000000"
                val client = WorkspaceTransport(
                    origin = origin,
                    token = { "fixture" },
                    storageGeneration = { generation },
                    expectedStorageGeneration = 1L,
                )
                generation = 2L
                client.saveCachedImage(path, directory, "image/png", byteArrayOf(1, 2, 3), expectedGeneration = 1L)
                assertFalse(directory.exists())
                server.enqueue(MockResponse().setHeader("Content-Type", "image/webp").setBody("preview"))
                assertFailsWith<IOException> { client.imagePreview(path, directory) }
                assertFalse(directory.exists())

                // If the directory already contains a newer session's file, a stale write must never delete it.
                directory.mkdirs()
                val newerFile = java.io.File(directory, "cli-newer.png").apply { writeText("newer-session") }
                var flipDuringWrite = 0
                val midWriteClient = WorkspaceTransport(
                    origin = origin,
                    token = { "fixture" },
                    storageGeneration = { if (++flipDuringWrite >= 4) 2L else 1L },
                    expectedStorageGeneration = 1L,
                )
                midWriteClient.saveCachedImage(path, directory, "image/png", byteArrayOf(1, 2, 3), expectedGeneration = 1L)
                assertTrue(newerFile.isFile)
                assertEquals("newer-session", newerFile.readText())
                assertTrue(directory.listFiles().orEmpty().none { it.name.endsWith(".tmp") })
            }
        } finally { root.deleteRecursively() }
    }
}
