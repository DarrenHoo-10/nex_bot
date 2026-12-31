package com.nexorai.nexbot.ui

import com.nexorai.nexbot.core.BotRow
import kotlin.test.Test
import kotlin.test.assertEquals
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class CompanionLookTest {
    private fun bot(id: String) = BotRow(id = id, name = "同伴")

    @Test
    fun `the first agent is NexBot`() {
        assertEquals(CompanionLook.Blue, CompanionLook.appearanceOf(bot("first"), "first"))
        assertEquals(CompanionLook.Blue, CompanionLook.appearanceOf(null, null))
    }

    @Test
    fun `unselected agents keep the original six hash slots`() {
        val looks = (0..40).map { CompanionLook.appearanceOf(bot("agent-$it"), "first").file }.toSet()
        assertEquals(setOf("blue", "green", "apricot", "iris", "petal", "slate"), looks)
        assertEquals(CompanionLook.Green, CompanionLook.appearanceOf(bot("a"), "first"))
    }

    @Test
    fun `notifications use the avatar chosen in the workspace`() {
        val oldest = BotRow(id = "main", createdAt = 1)
        val pinned = BotRow(id = "a", createdAt = 5)
        val bots = listOf(pinned, oldest)
        assertEquals(CompanionLook.Blue, CompanionLook.chosen(oldest, bots))
        assertEquals(CompanionLook.Green, CompanionLook.chosen(pinned, bots))
        assertEquals(CompanionLook.Petal, CompanionLook.chosen(pinned.copy(appearanceJson = """{"kind":"plush","id":"petal"}"""), bots))
        for (id in listOf("gold", "lagoon", "berry")) {
            val selected = oldest.copy(appearanceJson = """{"kind":"plush","id":"$id"}""")
            assertEquals(id, CompanionLook.chosen(selected, bots)?.file)
        }
        for ((id, asset) in mapOf("grok" to "grok-bot.png", "muse" to "muse-jolly.png", "dot" to "openai-dot.png")) {
            val external = pinned.copy(appearanceJson = """{"kind":"external","id":"$id"}""")
            assertEquals(asset, CompanionLook.chosen(external, bots)?.externalAsset)
        }
        assertEquals(null, CompanionLook.chosen(pinned.copy(appearanceJson = """{"kind":"external","id":"unknown"}"""), bots))
        assertEquals(null, CompanionLook.chosen(pinned.copy(appearanceJson = """{"kind":"custom","id":"avatar_12345678"}"""), bots))
    }

    @Test
    fun `labels follow the companion states`() {
        assertEquals("准备好了", companionLabel(CompanionState.Idle))
        assertEquals("正在思考", companionLabel(CompanionState.Thinking))
        assertEquals("正在执行", companionLabel(CompanionState.Working))
        assertEquals("等你批准", companionLabel(CompanionState.Approval))
        assertEquals("执行未完成", companionLabel(CompanionState.Failed))
        assertEquals("正在重新连接", companionLabel(CompanionState.Offline))
    }
}
