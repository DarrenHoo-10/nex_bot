package com.nexorai.nexbot.data

import android.content.Context
import com.nexorai.nexbot.core.CoreJson
import java.util.UUID
import kotlinx.serialization.Serializable

/**
 * One saved Core + session. The token is the only secret; it is sealed by
 * [SecretBox] before it touches shared preferences.
 */
@Serializable
data class StoredConnection(
    val origin: String = "",
    val publicCoreId: String = "",
    val workspaceCoreId: String = "",
    val name: String = "",
    val account: String = "",
    val token: String = "",
    val sessionId: String = "",
    val expiresAt: Long = 0,
    val storageEpoch: Long = 0,
)

interface ConnectionStore {
    fun clientInstanceId(): String? = null

    fun webStorageEpoch(): Long = 0L

    fun bumpWebStorageEpoch(): Long = webStorageEpoch()

    fun loadPendingCleanupNamespaces(): Set<String> = emptySet()

    fun savePendingCleanupNamespaces(namespaces: Set<String>): Boolean = true

    fun clearConnectionAndRecordCleanup(pendingNamespaces: Set<String>, nextEpoch: Long): Boolean {
        val savedPending = savePendingCleanupNamespaces(pendingNamespaces)
        if (webStorageEpoch() < nextEpoch) bumpWebStorageEpoch()
        clear()
        return savedPending
    }

    fun loadNotificationPreference(scopeKey: String): Boolean? = null

    fun saveNotificationPreference(scopeKey: String, enabled: Boolean) = Unit

    fun loadNotificationRules(scopeKey: String): String? = null

    fun saveNotificationRules(scopeKey: String, json: String) = Unit

    fun load(): StoredConnection?

    fun save(connection: StoredConnection)

    fun clear()
}

/** Seals bytes at rest. Android implementation is the Keystore; tests use a fake. */
interface SecretBox {
    fun seal(plain: String): String

    fun open(sealed: String): String?
}

class PrefsConnectionStore(context: Context, private val box: SecretBox) : ConnectionStore {
    private val prefs = context.getSharedPreferences("nexbot", Context.MODE_PRIVATE)

    override fun clientInstanceId(): String = prefs.getString(INSTANCE_KEY, null)
        ?: UUID.randomUUID().toString().also { prefs.edit().putString(INSTANCE_KEY, it).apply() }

    override fun webStorageEpoch(): Long = prefs.getLong(STORAGE_EPOCH_KEY, 0L)

    override fun bumpWebStorageEpoch(): Long {
        val current = prefs.getLong(STORAGE_EPOCH_KEY, 0L)
        val next = current + 1L
        return if (prefs.edit().putLong(STORAGE_EPOCH_KEY, next).commit()) next else current
    }

    override fun loadPendingCleanupNamespaces(): Set<String> =
        prefs.getStringSet(PENDING_CLEANUP_KEY, null)?.toSet().orEmpty()

    override fun savePendingCleanupNamespaces(namespaces: Set<String>): Boolean {
        val editor = prefs.edit()
        if (namespaces.isEmpty()) editor.remove(PENDING_CLEANUP_KEY)
        else editor.putStringSet(PENDING_CLEANUP_KEY, HashSet(namespaces))
        return editor.commit()
    }

    override fun clearConnectionAndRecordCleanup(pendingNamespaces: Set<String>, nextEpoch: Long): Boolean {
        val editor = prefs.edit()
            .remove(KEY)
            .putLong(STORAGE_EPOCH_KEY, maxOf(prefs.getLong(STORAGE_EPOCH_KEY, 0L), nextEpoch))
        if (pendingNamespaces.isEmpty()) editor.remove(PENDING_CLEANUP_KEY)
        else editor.putStringSet(PENDING_CLEANUP_KEY, HashSet(pendingNamespaces))
        return editor.commit()
    }

    override fun loadNotificationPreference(scopeKey: String): Boolean? {
        val key = NOTIFY_PREF_PREFIX + scopeKey
        return if (prefs.contains(key)) prefs.getBoolean(key, true) else null
    }

    override fun saveNotificationPreference(scopeKey: String, enabled: Boolean) {
        prefs.edit().putBoolean(NOTIFY_PREF_PREFIX + scopeKey, enabled).apply()
    }

    override fun loadNotificationRules(scopeKey: String): String? =
        prefs.getString(NOTIFY_RULES_PREFIX + scopeKey, null)

    override fun saveNotificationRules(scopeKey: String, json: String) {
        prefs.edit().putString(NOTIFY_RULES_PREFIX + scopeKey, json).apply()
    }

    override fun load(): StoredConnection? {
        val sealed = prefs.getString(KEY, null) ?: return null
        val plain = box.open(sealed) ?: run {
            // A key rotated away or a corrupt record: forget it rather than
            // looping on a connection nobody can read.
            prefs.edit().remove(KEY).apply()
            return null
        }
        return runCatching { CoreJson.decodeFromString(StoredConnection.serializer(), plain) }.getOrNull()
    }

    override fun save(connection: StoredConnection) {
        val plain = CoreJson.encodeToString(StoredConnection.serializer(), connection)
        prefs.edit().putString(KEY, box.seal(plain)).apply()
    }

    override fun clear() {
        if (!prefs.edit().remove(KEY).commit()) {
            prefs.edit().remove(KEY).apply()
        }
    }

    private companion object {
        const val KEY = "connection"
        const val INSTANCE_KEY = "client_instance_id"
        const val STORAGE_EPOCH_KEY = "web_storage_epoch"
        const val PENDING_CLEANUP_KEY = "pending_cleanup_namespaces"
        const val NOTIFY_PREF_PREFIX = "notify_pref_"
        const val NOTIFY_RULES_PREFIX = "notify_rules_"
    }
}
