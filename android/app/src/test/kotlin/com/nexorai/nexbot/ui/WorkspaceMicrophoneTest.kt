package com.nexorai.nexbot.ui

import android.Manifest
import android.content.pm.PackageManager
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import kotlin.test.assertContains
import kotlin.test.assertFalse
import kotlin.test.assertTrue

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class WorkspaceMicrophoneTest {
    @Test fun `packaged app declares both permissions needed for WebView capture`() {
        val app = RuntimeEnvironment.getApplication()
        val flags = PackageManager.PackageInfoFlags.of(PackageManager.GET_PERMISSIONS.toLong())
        val permissions = app.packageManager.getPackageInfo(app.packageName, flags).requestedPermissions.orEmpty().toList()
        assertContains(permissions, Manifest.permission.RECORD_AUDIO)
        assertContains(permissions, Manifest.permission.MODIFY_AUDIO_SETTINGS)
    }

    @Test fun `eligible workspace url accepts hash and query on own origin and rejects preview or foreign pages`() {
        val origin = "https://abc123.nexbot.invalid"
        assertTrue(isEligibleWorkspaceUrl("$origin/index.html", origin))
        assertTrue(isEligibleWorkspaceUrl("$origin/index.html#workspace", origin))
        assertTrue(isEligibleWorkspaceUrl("$origin/index.html?bot=1", origin))
        assertTrue(isEligibleWorkspaceUrl("$origin/", origin))
        assertFalse(isEligibleWorkspaceUrl("$origin/html-preview.html", origin))
        assertFalse(isEligibleWorkspaceUrl("$origin/api/cli-agents/sites/demo/index.html", origin))
        assertFalse(isEligibleWorkspaceUrl("https://other.nexbot.invalid/index.html", origin))
        assertFalse(isEligibleWorkspaceUrl("http://abc123.nexbot.invalid/index.html", origin))
        assertFalse(isEligibleWorkspaceUrl(null, origin))
    }
}
