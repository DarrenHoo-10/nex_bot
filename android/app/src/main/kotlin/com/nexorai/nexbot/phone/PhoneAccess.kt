package com.nexorai.nexbot.phone

import android.app.Activity
import android.app.AlertDialog
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Process
import android.provider.Settings
import android.provider.Telephony
import android.view.WindowManager
import androidx.core.app.NotificationCompat
import com.nexorai.nexbot.MainActivity
import com.nexorai.nexbot.NexBotApp
import com.nexorai.nexbot.R
import com.nexorai.nexbot.core.phoneDigest
import com.nexorai.nexbot.sync.Repository
import java.text.Collator
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.withContext
import org.json.JSONObject

internal data class PhoneGrant(val session: String, val packages: Set<String>, val version: Long)
internal data class PhoneAppChoice(val packageName: String, val label: String)
internal data class PhoneAppPicker(
    val owner: String,
    val hasExistingGrant: Boolean,
    val choices: List<PhoneAppChoice>,
    val initialSelected: Set<String>,
)

private val protectedPackages = Regex("(?:^|\\.)(?:settings|systemui|packageinstaller|permissioncontroller|securitycenter|authenticator|keychain|wallet|bank)(?:\\.|$)", RegexOption.IGNORE_CASE)

/** The WebView can open the native picker but cannot choose packages or grant access. */
internal class PhoneAccess(private val app: NexBotApp, private val repository: Repository) {
    private val preferences = app.getSharedPreferences("phone-access", Context.MODE_PRIVATE)
    private val manager = requireNotNull(app.getSystemService(NotificationManager::class.java))
    private val channel = "phone-control"
    private val notificationId = 2201
    val selection = MutableStateFlow(load())
    val picker = MutableStateFlow<PhoneAppPicker?>(null)
    var bound = false
    var status = "连接中"
    private var pendingReview: CompletableDeferred<Unit>? = null

    /** An interrupted write without a receipt stays fenced until the person checks the phone. */
    suspend fun review(operation: String) {
        val decision = CompletableDeferred<Unit>()
        pendingReview = decision
        picker.value = null
        try {
            show("请在设备设置核对上次${phoneActions[operation] ?: "操作"}")
            decision.await()
        } finally {
            pendingReview = null
            if (decision.isCompleted) current()?.let { show("已连接 · ${it.packages.size} 个应用") }
        }
    }

    init {
        manager.createNotificationChannel(NotificationChannel(channel, app.getString(R.string.phone_control), NotificationManager.IMPORTANCE_LOW))
    }

    private fun load(): PhoneGrant? {
        val session = preferences.getString("session", null) ?: return null
        val packages = preferences.getStringSet("packages", null)?.toSet().orEmpty()
        return PhoneGrant(session, packages, preferences.getLong("version", 1L)).takeIf { packages.isNotEmpty() }
    }

    private fun session(): String? {
        val state = repository.state.value
        val connection = state.connection ?: return null
        if (state.phase != Repository.Phase.Ready || connection.sessionId.isBlank() || connection.expiresAt <= System.currentTimeMillis()) return null
        return phoneDigest("${connection.origin}|${connection.publicCoreId}|${connection.sessionId}")
    }

    fun current(): PhoneGrant? = selection.value?.takeIf { it.session == session() }

    fun notificationsEnabled() = manager.areNotificationsEnabled() &&
        (manager.getNotificationChannel(channel)?.importance ?: 0) > NotificationManager.IMPORTANCE_NONE

    fun state(): JSONObject {
        val grant = current()
        val label = when {
            grant == null -> "未授权"
            !notificationsEnabled() -> "需要开启通知"
            !bound -> "需要开启无障碍服务"
            else -> status
        }
        return JSONObject().put("status", label).put("count", grant?.packages?.size ?: 0).put("review", pendingReview != null)
    }

    fun revoke() {
        picker.value = null
        selection.value = null
        preferences.edit().clear().apply()
        hide()
    }

    fun hide() = manager.cancel(notificationId)

    fun show(label: String) {
        status = label
        if (!notificationsEnabled()) return
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val stop = PendingIntent.getBroadcast(app, notificationId, Intent(app, RevokePhoneAccess::class.java), flags)
        val open = PendingIntent.getActivity(app, notificationId, Intent(app, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP), flags)
        val notification = NotificationCompat.Builder(app, channel)
            .setSmallIcon(R.drawable.ic_notification).setContentTitle(app.getString(R.string.phone_control))
            .setContentText(label).setOnlyAlertOnce(true).setOngoing(true).setContentIntent(open)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE).setDeleteIntent(stop)
            .addAction(R.drawable.ic_notification, "停止并撤销授权", stop).build()
        manager.notify(notificationId, notification)
    }

    @Suppress("DEPRECATION")
    private fun excludedPackages(): Set<String?> {
        val home = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME)
        return setOf(app.packageName, Telephony.Sms.getDefaultSmsPackage(app),
            Settings.Secure.getString(app.contentResolver, Settings.Secure.DEFAULT_INPUT_METHOD)?.substringBefore('/'),
            app.packageManager.resolveActivity(home, 0)?.activityInfo?.packageName)
    }

    @Suppress("DEPRECATION")
    private fun installedAt(pkg: String) = runCatching { app.packageManager.getPackageInfo(pkg, 0).firstInstallTime }.getOrNull()

    /** A package reinstalled under the same name or promoted to a protected role needs fresh consent. */
    fun allowed(grant: PhoneGrant, pkg: String): Boolean = pkg in grant.packages && !protectedPackages.containsMatchIn(pkg) &&
        pkg !in excludedPackages() && installedAt(pkg) == preferences.getLong("installed:$pkg", -1L)

    /** Only user-launchable apps. Never include the controller, home, SMS, keyboard or OS permission surfaces. */
    @Suppress("DEPRECATION")
    fun apps(): Map<String, String> {
        val pm = app.packageManager
        val excluded = excludedPackages()
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        return pm.queryIntentActivities(launcher, 0).asSequence().mapNotNull { info ->
            val activity = info.activityInfo ?: return@mapNotNull null
            val name = activity.packageName
            if (!activity.exported || activity.applicationInfo.uid < Process.FIRST_APPLICATION_UID || name in excluded ||
                protectedPackages.containsMatchIn(name)) return@mapNotNull null
            val label = info.loadLabel(pm).toString().replace(Regex("[\\p{Cc}\\p{Cf}]"), "").take(60)
            name to label
        }.toMap()
    }

    suspend fun configure(activity: Activity) {
        val owner = session() ?: error("请重新登录")
        check(activity.hasWindowFocus() && !activity.isFinishing) { "请在手机上设置" }
        pendingReview?.let { decision ->
            AlertDialog.Builder(activity).setTitle("核对上次手机操作")
                .setMessage("连接中断，操作可能已经生效。请先检查实际结果，确认后不会重试。")
                .setNegativeButton("取消", null).setNeutralButton("撤销授权") { _, _ -> revoke() }
                .setPositiveButton("已核对") { _, _ ->
                    if (owner == session() && pendingReview === decision) decision.complete(Unit)
                }.create().showProtected()
            return
        }
        val grant = current()
        val (choices, selectedBefore) = withContext(Dispatchers.IO) {
            val selectedSet = grant?.packages?.filter { allowed(grant, it) }.orEmpty().toSet()
            val collator = Collator.getInstance()
            val sorted = apps().entries
                .sortedWith(
                    compareBy<Map.Entry<String, String>> { it.key !in selectedSet }
                        .thenBy(collator) { it.value }
                        .thenBy { it.key },
                )
                .map { PhoneAppChoice(it.key, it.value) }
            sorted to selectedSet
        }
        if (session() != owner || grant != current() || !activity.hasWindowFocus() || activity.isFinishing) return
        picker.value = PhoneAppPicker(
            owner = owner,
            hasExistingGrant = grant != null,
            choices = choices,
            initialSelected = selectedBefore,
        )
    }

    fun dismissPicker() {
        picker.value = null
    }

    fun revokeFromPicker(owner: String) {
        picker.value = null
        if (session() == owner) revoke()
    }

    fun submitPicker(activity: Activity, owner: String, selected: Set<String>) {
        picker.value = null
        if (session() != owner || activity.isFinishing) return
        val excluded = excludedPackages()
        val valid = selected.filterTo(LinkedHashSet()) { !protectedPackages.containsMatchIn(it) && it !in excluded }
        if (valid.isEmpty()) revoke() else confirm(activity, owner, valid)
    }

    private fun confirm(activity: Activity, owner: String, selected: Set<String>) {
        if (!notificationsEnabled()) {
            val intent = Intent(if (manager.areNotificationsEnabled()) Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS else Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, app.packageName).putExtra(Settings.EXTRA_CHANNEL_ID, channel)
            activity.startActivity(intent)
            return
        }
        AlertDialog.Builder(activity).setTitle("授权 ${selected.size} 个应用")
            .setMessage("本次登录期间，助手可在解锁后打开、读取和滚动所选应用。界面内容会发送给 Core 和模型，可能保留在会话记录中。点击、输入、截图等操作需在手机上确认。")
            .setNegativeButton("取消", null).setPositiveButton("同意并授权") { _, _ ->
                if (session() != owner) return@setPositiveButton
                val version = maxOf(System.currentTimeMillis(), (selection.value?.version ?: 0L) + 1L)
                val editor = preferences.edit().clear().putString("session", owner).putStringSet("packages", selected).putLong("version", version)
                for (pkg in selected) editor.putLong("installed:$pkg", installedAt(pkg) ?: return@setPositiveButton)
                editor.apply()
                selection.value = PhoneGrant(owner, selected, version)
                if (!bound) activity.startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }.create().showProtected()
    }
}

internal fun AlertDialog.showProtected() {
    window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
    window?.decorView?.filterTouchesWhenObscured = true
    show()
}

class RevokePhoneAccess : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        (context.applicationContext as NexBotApp).phoneAccess.revoke()
    }
}
