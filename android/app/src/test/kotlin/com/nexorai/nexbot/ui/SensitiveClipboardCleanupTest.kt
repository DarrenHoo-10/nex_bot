package com.nexorai.nexbot.ui

import org.junit.Test
import kotlin.test.assertEquals

class SensitiveClipboardCleanupTest {
    private val copied = "digest-of-copied-secret"
    private val deadline = 30_000L

    @Test fun `waits for the deadline without reading the clipboard`() {
        var reads = 0
        assertEquals(ClipboardCleanup.WAIT, sensitiveClipboardCleanup(copied, deadline - 1, deadline, focused = true) { reads++; copied })
        assertEquals(0, reads)
    }

    @Test fun `a clipboard hidden in the background stays pending and is cleared when focus returns`() {
        // Android 10+: the timer fires while another app is in front and reads null.
        assertEquals(ClipboardCleanup.WAIT, sensitiveClipboardCleanup(copied, deadline, deadline, focused = false) { null })
        assertEquals(ClipboardCleanup.CLEAR, sensitiveClipboardCleanup(copied, deadline + 60_000, deadline, focused = true) { copied })
    }

    @Test fun `content the user replaced is never cleared`() {
        assertEquals(ClipboardCleanup.FORGET, sensitiveClipboardCleanup(copied, deadline, deadline, focused = true) { "other" })
        assertEquals(ClipboardCleanup.FORGET, sensitiveClipboardCleanup(copied, deadline, deadline, focused = false) { "other" })
    }

    @Test fun `an empty clipboard with focus ends the cleanup and a readable match clears without focus`() {
        assertEquals(ClipboardCleanup.FORGET, sensitiveClipboardCleanup(copied, deadline, deadline, focused = true) { null })
        // Android 9 and older can read the clipboard from the background.
        assertEquals(ClipboardCleanup.CLEAR, sensitiveClipboardCleanup(copied, deadline, deadline, focused = false) { copied })
    }
}
