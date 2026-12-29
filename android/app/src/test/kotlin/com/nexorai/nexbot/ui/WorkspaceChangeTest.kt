package com.nexorai.nexbot.ui

import com.nexorai.nexbot.core.LiveFrame
import com.nexorai.nexbot.core.SseFrame
import com.nexorai.nexbot.core.toLiveFrame
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import kotlin.test.assertEquals
import kotlin.test.assertFalse

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class WorkspaceChangeTest {
    private fun forward(data: String): JSONObject {
        val frame = SseFrame(data, "change", null).toLiveFrame() as LiveFrame.Change
        return JSONObject(frame.toWorkspaceChangeJson())
    }

    @Test fun `heartbeats keep the workspace identity from the state snapshot`() {
        val sync = """{"coreId":"public","workspaceCoreId":"workspace-a","bootId":"boot","cursor":7,"privacyEpoch":0,"revision":3}"""
        val change = forward(sync)
        assertEquals("public", change.getString("coreId"))
        assertEquals("workspace-a", change.getString("workspaceCoreId"))
        assertEquals("boot", change.getString("bootId"))
        assertEquals(3L, change.getLong("revision"))
        assertFalse(change.getBoolean("reset"))
    }

    @Test fun `single workspace cores still omit the optional workspace id`() {
        val change = forward("""{"coreId":"single","bootId":"boot","cursor":0,"privacyEpoch":0}""")
        assertEquals("single", change.getString("coreId"))
        assertFalse(change.has("workspaceCoreId"))
    }
}
