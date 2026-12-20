package com.nexorai.nexbot.ui

import android.webkit.WebView
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertFalse

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class WorkspaceZoomTest {
    @Test fun `workspace disables page zoom without resetting the user's text size`() {
        val web = WebView(RuntimeEnvironment.getApplication())
        try {
            with(web.settings) {
                setSupportZoom(true)
                builtInZoomControls = true
                displayZoomControls = true
                textZoom = 125

                lockWorkspaceZoom()

                assertFalse(supportZoom())
                assertFalse(builtInZoomControls)
                assertFalse(displayZoomControls)
                assertEquals(125, textZoom)
            }
        } finally {
            web.destroy()
        }
    }

    @Test fun `bundled workspace viewport is locked to the device width at one scale`() {
        val assets = RuntimeEnvironment.getApplication().assets
        val html = assets.open("workspace/index.html").bufferedReader().use { it.readText() }
        val tag = Regex("""<meta\b[^>]*\bname="viewport"[^>]*>""").findAll(html).single().value
        val directives = tag.substringAfter("content=\"").substringBefore('"').split(',').map { it.trim() }
        for (directive in listOf("width=device-width", "initial-scale=1", "minimum-scale=1",
            "maximum-scale=1", "user-scalable=no", "viewport-fit=cover")) {
            assertContains(directives, directive)
        }
    }
}
