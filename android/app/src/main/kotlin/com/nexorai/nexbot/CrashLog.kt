package com.nexorai.nexbot

import android.content.Context
import android.os.Build
import android.util.Log
import kotlinx.coroutines.CoroutineExceptionHandler
import java.io.File
import java.io.PrintWriter
import java.io.StringWriter
import java.time.Instant

/**
 * Lightweight app-private crash & error recorder (`filesDir/crash-log.txt`).
 * Bounded in size and never exported by Android backup (`allowBackup="false"`).
 */
internal object CrashLog {
    private const val TAG = "NexBotCrash"
    private const val FILE_NAME = "crash-log.txt"
    private const val MAX_BYTES = 128 * 1024L
    private const val KEEP_BYTES = 64 * 1024
    private val lock = Any()
    @Volatile private var installed = false

    fun install(context: Context) {
        if (installed) return
        synchronized(lock) {
            if (installed) return
            installed = true
            val appContext = context.applicationContext
            val previous = Thread.getDefaultUncaughtExceptionHandler()
            Thread.setDefaultUncaughtExceptionHandler { thread, throwable ->
                record(appContext, "uncaught:${thread.name}", throwable.message ?: throwable.javaClass.simpleName, throwable)
                previous?.uncaughtException(thread, throwable)
            }
        }
    }

    fun handler(context: Context, source: String): CoroutineExceptionHandler {
        val appContext = context.applicationContext
        return CoroutineExceptionHandler { _, throwable ->
            record(appContext, "coroutine:$source", throwable.message ?: throwable.javaClass.simpleName, throwable)
        }
    }

    fun record(context: Context, source: String, detail: String, throwable: Throwable? = null) {
        val appContext = context.applicationContext
        val entry = buildString {
            append("=== ").append(Instant.now()).append(" [").append(source).append("] ")
            append(Build.MODEL).append(" / API ").append(Build.VERSION.SDK_INT).append(" ===\n")
            append(detail).append('\n')
            if (throwable != null) {
                val sw = StringWriter()
                throwable.printStackTrace(PrintWriter(sw))
                append(sw.toString())
                if (!endsWith('\n')) append('\n')
            }
        }
        Log.e(TAG, entry)
        synchronized(lock) {
            runCatching {
                val file = File(appContext.filesDir, FILE_NAME)
                if (file.exists() && file.length() > MAX_BYTES) {
                    val bytes = file.readBytes()
                    val start = (bytes.size - KEEP_BYTES).coerceAtLeast(0)
                    file.writeBytes(bytes.copyOfRange(start, bytes.size))
                }
                file.appendText(entry)
            }
        }
    }
}
