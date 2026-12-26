package com.nexorai.nexbot.ui

import android.Manifest
import android.content.ContentUris
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Base64
import android.util.Size
import androidx.core.content.FileProvider
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import kotlin.math.max
import kotlin.math.roundToInt

/** Native media helper for the Android inline composer photo tray (recent photos, camera, gallery). */
internal object PhotoTrayBridge {
    const val THUMB_ROUTE = "/__nex_android_photo_thumb"
    private const val RECENT_LIMIT = 40
    private const val THUMB_WIDTH = 360
    private const val THUMB_HEIGHT = 480
    private const val COMPRESS_MAX_EDGE = 1920
    private const val ORIGINAL_MAX_EDGE = 8192
    private const val MAX_IMAGE_BYTES = 5 * 1024 * 1024
    private const val MAX_RAW_DECODE_BYTES = 32 * 1024 * 1024
    /** What Core reads as a picture (shared/cli-images.ts). */
    private val UPLOADABLE_MIMES = setOf("image/png", "image/jpeg", "image/jpg", "image/webp")

    fun photoPermissionsToRequest(): Array<String> = when {
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE -> arrayOf(
            Manifest.permission.READ_MEDIA_IMAGES,
            Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
        )
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU -> arrayOf(
            Manifest.permission.READ_MEDIA_IMAGES,
        )
        else -> arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
    }

    fun photoPermissionStatus(context: Context): String {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (context.checkSelfPermission(Manifest.permission.READ_MEDIA_IMAGES) == PackageManager.PERMISSION_GRANTED) {
                return "granted"
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
                context.checkSelfPermission(Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED) == PackageManager.PERMISSION_GRANTED
            ) {
                return "limited"
            }
            return "denied"
        }
        return if (context.checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED) {
            "granted"
        } else {
            "denied"
        }
    }

    fun hasReadablePhotoPermission(context: Context): Boolean = photoPermissionStatus(context) != "denied"

    fun queryRecentPhotos(context: Context): JSONObject {
        val status = photoPermissionStatus(context)
        val items = JSONArray()
        if (status == "denied") {
            return JSONObject().put("permission", status).put("items", items)
        }
        val projection = arrayOf(
            MediaStore.Images.Media._ID,
            MediaStore.Images.Media.DISPLAY_NAME,
            MediaStore.Images.Media.MIME_TYPE,
            MediaStore.Images.Media.WIDTH,
            MediaStore.Images.Media.HEIGHT,
            MediaStore.Images.Media.SIZE,
            MediaStore.Images.Media.DATE_ADDED,
        )
        runCatching {
            context.contentResolver.query(
                MediaStore.Images.Media.EXTERNAL_CONTENT_URI,
                projection,
                null,
                null,
                "${MediaStore.Images.Media.DATE_ADDED} DESC",
            )?.use { cursor ->
                val idCol = cursor.getColumnIndexOrThrow(MediaStore.Images.Media._ID)
                val nameCol = cursor.getColumnIndex(MediaStore.Images.Media.DISPLAY_NAME)
                val mimeCol = cursor.getColumnIndex(MediaStore.Images.Media.MIME_TYPE)
                val widthCol = cursor.getColumnIndex(MediaStore.Images.Media.WIDTH)
                val heightCol = cursor.getColumnIndex(MediaStore.Images.Media.HEIGHT)
                val sizeCol = cursor.getColumnIndex(MediaStore.Images.Media.SIZE)
                var count = 0
                while (cursor.moveToNext() && count < RECENT_LIMIT) {
                    val id = cursor.getLong(idCol)
                    val size = if (sizeCol >= 0) cursor.getLong(sizeCol) else 0L
                    if (id <= 0L || size <= 0L) continue
                    val name = if (nameCol >= 0) cursor.getString(nameCol).orEmpty() else ""
                    val mime = if (mimeCol >= 0) cursor.getString(mimeCol).orEmpty() else "image/jpeg"
                    val width = if (widthCol >= 0) cursor.getInt(widthCol) else 0
                    val height = if (heightCol >= 0) cursor.getInt(heightCol) else 0
                    items.put(
                        JSONObject()
                            .put("id", id.toString())
                            .put("name", name.ifBlank { "photo-$id.jpg" })
                            .put("mime", mime.ifBlank { "image/jpeg" })
                            .put("width", width)
                            .put("height", height)
                            .put("size", size)
                            .put("thumbUrl", "$THUMB_ROUTE?id=$id"),
                    )
                    count += 1
                }
            }
        }
        return JSONObject().put("permission", status).put("items", items)
    }

    fun loadThumbnailBytes(context: Context, id: Long): ByteArray? {
        if (id <= 0L || !hasReadablePhotoPermission(context)) return null
        val uri = ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, id)
        val bitmap: Bitmap = try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                context.contentResolver.loadThumbnail(uri, Size(THUMB_WIDTH, THUMB_HEIGHT), null)
            } else {
                decodeSampledBitmap(context, uri, THUMB_HEIGHT) ?: return null
            }
        } catch (_: Throwable) {
            return null
        }
        return try {
            val out = ByteArrayOutputStream()
            bitmap.compress(Bitmap.CompressFormat.JPEG, 76, out)
            out.toByteArray()
        } finally {
            bitmap.recycle()
        }
    }

    fun createCameraFile(context: Context): Pair<File, Uri> {
        val dir = File(context.cacheDir, "camera").apply { mkdirs() }
        val cutoff = System.currentTimeMillis() - 60L * 60L * 1000L
        dir.listFiles()?.forEach { file ->
            if (file.lastModified() < cutoff) runCatching { file.delete() }
        }
        val target = File(dir, "photo-${System.currentTimeMillis()}.jpg")
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.updates", target)
        return target to uri
    }

    fun readMediaIds(context: Context, ids: List<Long>, original: Boolean): JSONArray {
        val uris = ids.filter { it > 0L }.map {
            ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, it)
        }
        return readUris(context, uris, original)
    }

    fun readUris(context: Context, uris: List<Uri>, original: Boolean): JSONArray {
        val result = JSONArray()
        for ((index, uri) in uris.withIndex()) {
            val encoded = encodeUri(context, uri, original, fallbackName = "照片-${index + 1}.jpg")
            result.put(encoded)
        }
        return result
    }

    fun readCameraFile(context: Context, file: File, original: Boolean): JSONArray {
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.updates", file)
        val encoded = encodeUri(context, uri, original, fallbackName = file.name)
        return JSONArray().put(encoded)
    }

    private fun encodeUri(context: Context, uri: Uri, original: Boolean, fallbackName: String): JSONObject {
        val resolver = context.contentResolver
        val detectedMime = resolver.getType(uri)?.substringBefore(';')?.trim().orEmpty()
        val displayName = queryDisplayName(context, uri)?.ifBlank { null } ?: fallbackName
        val sourceMime = detectedMime.ifBlank { inferMime(displayName) }
        // HEIC and the like are not read as a picture by Core: an original keeps its size and becomes a JPEG.
        if (original && sourceMime.lowercase() in UPLOADABLE_MIMES) {
            val raw = readBounded(context, uri, MAX_IMAGE_BYTES)
                ?: throw IllegalStateException("原图超过 5 MB，请取消勾选原图后重试")
            check(raw.isNotEmpty()) { "图片内容为空" }
            return JSONObject()
                .put("name", ensureExtension(displayName, sourceMime))
                .put("mime", sourceMime)
                .put("base64", Base64.encodeToString(raw, Base64.NO_WRAP))
        }
        val bitmap = decodeScaledBitmap(context, uri, if (original) ORIGINAL_MAX_EDGE else COMPRESS_MAX_EDGE)
            ?: run {
                val raw = readBounded(context, uri, MAX_IMAGE_BYTES)
                    ?: throw IllegalStateException("图片超过 5 MB，请压缩后重试")
                check(raw.isNotEmpty()) { "图片内容为空" }
                return JSONObject()
                    .put("name", ensureExtension(displayName, sourceMime))
                    .put("mime", sourceMime)
                    .put("base64", Base64.encodeToString(raw, Base64.NO_WRAP))
            }
        val compressed = try {
            if (original) {
                compressJpeg(bitmap, quality = 95).let { first ->
                    if (first.size <= MAX_IMAGE_BYTES) first else compressJpeg(bitmap, quality = 82)
                }
            } else {
                compressJpeg(bitmap, quality = 82).let { first ->
                    if (first.size <= MAX_IMAGE_BYTES) first else compressJpeg(bitmap, quality = 68)
                }
            }
        } finally {
            bitmap.recycle()
        }
        check(compressed.isNotEmpty() && compressed.size <= MAX_IMAGE_BYTES) {
            if (original) "原图超过 5 MB，请取消勾选原图后重试" else "图片超过 5 MB，请选择更小的图片"
        }
        val baseName = displayName.substringBeforeLast('.', displayName).ifBlank { "照片" }
        return JSONObject()
            .put("name", "$baseName.jpg")
            .put("mime", "image/jpeg")
            .put("base64", Base64.encodeToString(compressed, Base64.NO_WRAP))
    }

    private fun compressJpeg(bitmap: Bitmap, quality: Int): ByteArray {
        val out = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.JPEG, quality, out)
        return out.toByteArray()
    }

    private fun decodeScaledBitmap(context: Context, uri: Uri, maxEdge: Int): Bitmap? {
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val source = ImageDecoder.createSource(context.contentResolver, uri)
                ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
                    decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                    val w = info.size.width
                    val h = info.size.height
                    val longest = max(w, h)
                    if (longest > maxEdge && w > 0 && h > 0) {
                        val scale = maxEdge.toDouble() / longest.toDouble()
                        decoder.setTargetSize(
                            max(1, (w * scale).roundToInt()),
                            max(1, (h * scale).roundToInt()),
                        )
                    }
                }
            } else {
                decodeSampledBitmap(context, uri, maxEdge)
            }
        } catch (_: Throwable) {
            null
        }
    }

    private fun decodeSampledBitmap(context: Context, uri: Uri, maxEdge: Int): Bitmap? {
        val resolver = context.contentResolver
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        resolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, bounds) } ?: return null
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
        var sample = 1
        while (max(bounds.outWidth / sample, bounds.outHeight / sample) > maxEdge * 2) {
            sample *= 2
        }
        val opts = BitmapFactory.Options().apply { inSampleSize = sample }
        val decoded = resolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, opts) } ?: return null
        val longest = max(decoded.width, decoded.height)
        if (longest <= maxEdge) return decoded
        val scale = maxEdge.toDouble() / longest.toDouble()
        val scaled = Bitmap.createScaledBitmap(
            decoded,
            max(1, (decoded.width * scale).roundToInt()),
            max(1, (decoded.height * scale).roundToInt()),
            true,
        )
        if (scaled !== decoded) decoded.recycle()
        return scaled
    }

    private fun readBounded(context: Context, uri: Uri, maxBytes: Int): ByteArray? {
        val stream = context.contentResolver.openInputStream(uri) ?: return null
        return stream.use { input ->
            val out = ByteArrayOutputStream()
            val buf = ByteArray(16 * 1024)
            var total = 0
            while (true) {
                val read = input.read(buf)
                if (read < 0) break
                total += read
                if (total > maxBytes || total > MAX_RAW_DECODE_BYTES) return@use null
                out.write(buf, 0, read)
            }
            out.toByteArray()
        }
    }

    private fun queryDisplayName(context: Context, uri: Uri): String? = runCatching {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) cursor.getString(0) else null
        }
    }.getOrNull()

    private fun inferMime(name: String): String = when (name.substringAfterLast('.', "").lowercase()) {
        "png" -> "image/png"
        "webp" -> "image/webp"
        "gif" -> "image/gif"
        "heic", "heif" -> "image/heic"
        else -> "image/jpeg"
    }

    private fun ensureExtension(name: String, mime: String): String {
        if ('.' in name) return name
        val ext = when (mime.lowercase()) {
            "image/png" -> "png"
            "image/webp" -> "webp"
            "image/gif" -> "gif"
            else -> "jpg"
        }
        return "$name.$ext"
    }
}
