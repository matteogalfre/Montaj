// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.media

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.os.Build
import android.util.Log
import android.util.LruCache
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import app.concat.editor.api.ConcatApi
import app.concat.editor.api.Peaks
import kotlin.math.roundToInt
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import java.security.MessageDigest

/** One strip as asked for: the file, the stretch of it, how many pictures and how tall. */
data class StripKey(val file: String, val from: Double, val to: Double, val count: Int, val height: Int) {
    /** The same strip at any count: what stands in while the right count loads. */
    val range get() = RangeKey(file, from, to, height)
}

data class RangeKey(val file: String, val from: Double, val to: Double, val height: Int)

/**
 * The timeline's pictures and sound outlines (`media.filmstrip`,
 * `media.peaks`), fetched once and kept in memory, least recently used
 * first out. Reads come from drawing code on the main thread and never
 * block: a miss starts the request and returns what it has, and
 * [version] changes when something lands so whatever drew it draws again.
 *
 * A video's strip is kept in [kept] as well: each is up to sixty keyframes
 * of 4K decoded, and a project opened again asks for the same ones.
 */
class MediaCache(private val api: ConcatApi, private val scope: CoroutineScope, private val kept: File) {
    /** Read by whatever draws from the cache, so a load redraws it. */
    var version by mutableIntStateOf(0)
        private set

    private val strips = object : LruCache<StripKey, ImageBitmap>(STRIP_BYTES) {
        override fun sizeOf(key: StripKey, value: ImageBitmap) = value.width * value.height * 4
    }
    private val nearest = object : LruCache<RangeKey, ImageBitmap>(STRIP_BYTES / 4) {
        override fun sizeOf(key: RangeKey, value: ImageBitmap) = value.width * value.height * 4
    }
    private val peaks = LruCache<String, Peaks>(48)
    private val pending = HashSet<Any>()
    private val refused = HashSet<Any>()
    private val gate = Semaphore(2)

    /** The strip for [key], or the nearest one held for the same stretch, or null while it loads. */
    fun strip(key: StripKey): ImageBitmap? {
        strips.get(key)?.let { return it }
        if (key !in pending && key !in refused) {
            pending += key
            scope.launch(Dispatchers.Main) {
                try {
                    val file = withContext(Dispatchers.IO) { keptAt(key) }
                    val still = key.to <= key.from
                    val image = if (still) withContext(Dispatchers.IO) { picture(File(key.file), key.height) } else withContext(Dispatchers.IO) { file?.let(::read) } ?: gate.withPermit {
                        val bytes = api.mediaFilmstrip(key.file, key.from, key.to, key.count, key.height)
                        withContext(Dispatchers.Default) { BitmapFactory.decodeByteArray(bytes, 0, bytes.size) }
                    }?.also { made ->
                        if (file != null) scope.launch(Dispatchers.IO) { keep(made, file) }
                    }
                    if (image != null) {
                        val drawn = image.asImageBitmap()
                        strips.put(key, drawn)
                        nearest.put(key.range, drawn)
                        version++
                    } else {
                        refused += key
                    }
                } catch (error: Exception) {
                    // An engine without the method, a file that will not decode:
                    // the clip keeps its plain colour.
                    Log.w(TAG, "no filmstrip for ${key.file}: ${error.message}")
                    refused += key
                } finally {
                    pending -= key
                }
            }
        }
        return nearest.get(key.range)
    }

    /** [file]'s sound outline, or null while it loads. */
    fun peaks(projectPath: String?, file: String): Peaks? {
        peaks.get(file)?.let { return it }
        val key = "peaks:$file"
        if (key !in pending && key !in refused) {
            pending += key
            scope.launch(Dispatchers.Main) {
                try {
                    val outline = gate.withPermit { api.mediaPeaks(projectPath, file, PER_SECOND) }
                    peaks.put(file, outline)
                    version++
                } catch (error: Exception) {
                    Log.w(TAG, "no peaks for $file: ${error.message}")
                    refused += key
                } finally {
                    pending -= key
                }
            }
        }
        return null
    }

    /** Where [key]'s strip is kept, named by the file's path, size and time too; null for a still, which is one decode. */
    private fun keptAt(key: StripKey): File? {
        if (key.to <= key.from) return null
        val source = File(key.file)
        val length = source.length()
        if (length == 0L) return null
        val name = "${key.file}|$length|${source.lastModified()}|${key.from}|${key.to}|${key.count}|${key.height}"
        val digest = MessageDigest.getInstance("SHA-256").digest(name.toByteArray())
        return File(kept, digest.take(16).joinToString("") { "%02x".format(it) } + ".jpg")
    }

    /** A photo, upright, [height] tall: the engine makes strips of what has a length only. */
    private fun picture(file: File, height: Int): Bitmap? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) {
            val size = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeFile(file.path, size)
            return BitmapFactory.decodeFile(file.path, BitmapFactory.Options().apply { inSampleSize = (size.outHeight / height).coerceAtLeast(1) })
        }
        return ImageDecoder.decodeBitmap(ImageDecoder.createSource(file)) { decoder, info, _ ->
            val by = height.toFloat() / info.size.height
            decoder.setTargetSize((info.size.width * by).roundToInt().coerceAtLeast(1), height)
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        }
    }

    private fun read(file: File): Bitmap? {
        if (!file.isFile) return null
        // Its time is when it was last used, which is what [trim] goes by.
        file.setLastModified(System.currentTimeMillis())
        return BitmapFactory.decodeFile(file.path)
    }

    /** Best effort: a strip that cannot be kept is only made again. */
    private fun keep(image: Bitmap, file: File) {
        val part = File(kept, "${file.name}.part")
        try {
            kept.mkdirs()
            val written = part.outputStream().use { image.compress(Bitmap.CompressFormat.JPEG, 85, it) }
            if (!written || !part.renameTo(file)) part.delete()
            trim()
        } catch (error: IOException) {
            part.delete()
            Log.w(TAG, "strip not kept: ${error.message}")
        }
    }

    /** The strips least lately used go once there are more than [KEPT_BYTES] of them. */
    private fun trim() {
        val files = kept.listFiles { file -> file.name.endsWith(".jpg") } ?: return
        var held = files.sumOf { it.length() }
        for (file in files.sortedBy { it.lastModified() }) {
            if (held <= KEPT_BYTES) return
            val length = file.length()
            if (file.delete()) held -= length
        }
    }

    companion object {
        private const val TAG = "concat-media"
        private const val KEPT_BYTES = 64L * 1024 * 1024
        private const val STRIP_BYTES = 24 * 1024 * 1024
        const val PER_SECOND = 20

        /** The strip counts asked for: a few sizes, so zooming reuses strips rather than asking anew at every step. */
        private val COUNTS = intArrayOf(1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 60)

        fun bucket(wanted: Int): Int = COUNTS.firstOrNull { it >= wanted } ?: COUNTS.last()
    }
}
