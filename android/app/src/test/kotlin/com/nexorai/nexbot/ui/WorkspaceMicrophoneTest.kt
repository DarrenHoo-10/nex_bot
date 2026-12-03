package com.nexorai.nexbot.ui

import android.Manifest
import android.content.pm.PackageManager
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import kotlin.test.assertContains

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
}
