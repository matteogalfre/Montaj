// SPDX-License-Identifier: AGPL-3.0-or-later

package app.concat.editor.media

import android.content.Context
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaExtractor
import android.media.MediaFormat
import android.net.Uri
import android.util.Log
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem as PlayerItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.UnstableApi
import androidx.media3.effect.Presentation
import androidx.media3.transformer.Composition
import androidx.media3.transformer.DefaultEncoderFactory
import androidx.media3.transformer.EditedMediaItem
import androidx.media3.transformer.EditedMediaItemSequence
import androidx.media3.transformer.Effects
import androidx.media3.transformer.ExportException
import androidx.media3.transformer.ExportResult
import androidx.media3.transformer.ProgressHolder
import androidx.media3.transformer.Transformer
import androidx.media3.transformer.VideoEncoderSettings
import app.concat.editor.api.MediaItem
import app.concat.editor.engine.EngineBridge
import app.concat.editor.engine.Wakefulness
import app.concat.editor.export.ExportManager
import app.concat.editor.export.ExportState
import java.io.File
import java.io.IOException
import java.security.MessageDigest
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * A light copy, for the preview, of each heavy video the phone's chips
 * cannot show as it is: 4K or HDR in ten bits, which the engine decodes on
 * the processor. Eight-bit footage needs none, whatever its size: the engine
 * plays it straight from the video chip (concat-media's surface.rs).
 *
 * The copy is 1080p, eight bits, upright, a keyframe every quarter second,
 * written once by the phone's video chip without passing through memory,
 * and handed to the engine, which reads it for the preview and the
 * timeline's pictures only: an export reads the file itself.
 *
 * One at a time, never while an export runs, and none started while the
 * phone is [hot]. They live in the project's folder and go with it. Used
 * from the main thread.
 */
class LightCopies(
    private val context: Context,
    private val engine: EngineBridge,
    private val exports: ExportManager,
    private val hot: StateFlow<Boolean>,
    private val scope: CoroutineScope,
    project: String,
    private val onAdopted: () -> Unit,
    private val onFailed: (MediaItem) -> Unit,
) {
    private val folder = File(project, FOLDER)
    private val known = HashSet<String>()
    private val waiting = ArrayDeque<MediaItem>()
    private var worker: Job? = null
    private var finished = 0
    private var total = 0

    private val _progress = MutableStateFlow<Float?>(null)

    /** How far the copies being written are, all together (0..1); none while there is nothing to write. */
    val progress: StateFlow<Float?> = _progress

    /** Hands the engine the copy of every video in [media] that has one, and queues the ones that need one. */
    fun ensure(media: List<MediaItem>) {
        waiting += media.filter { it.kind == "video" && known.add(it.path) }
        if (waiting.isEmpty() || worker?.isActive == true) return
        worker = scope.launch(Dispatchers.Main) {
            try {
                while (true) prepare(waiting.removeFirstOrNull() ?: break)
            } finally {
                finished = 0
                total = 0
                _progress.value = null
                Wakefulness.copying.value = false
            }
        }
    }

    /** Stops writing: the project is closing. The next opening takes up what is missing. */
    fun stop() {
        worker?.cancel()
        waiting.clear()
    }

    /** Deletes the copies nothing needs any more, and what a stopped run left half written. */
    suspend fun sweep(media: List<MediaItem>) = withContext(Dispatchers.IO) {
        val kept = media.filter { it.kind == "video" && needsCopy(it, File(it.path)) }.mapTo(HashSet()) { copyOf(File(it.path)).name }
        folder.listFiles()?.filter { it.name !in kept }?.forEach { it.delete() }
    }

    private suspend fun prepare(item: MediaItem) {
        val source = File(item.path)
        val copy = copyOf(source)
        try {
            if (!withContext(Dispatchers.IO) { source.isFile && needsCopy(item, source) }) return
            val ready = withContext(Dispatchers.IO) { copy.isFile }
            if (!ready) {
                total = finished + 1 + waiting.size
                _progress.value = finished.toFloat() / total
                exports.state.first { it !is ExportState.Running }
                hot.first { !it }
                write(item, source, copy)
                finished += 1
            }
            withContext(Dispatchers.IO) { engine.adoptLightCopy(item.path, copy.absolutePath) }
            onAdopted()
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            // The preview goes on reading the file itself.
            Log.w(TAG, "no light copy of ${source.name}", error)
            finished += 1
            onFailed(item)
        }
    }

    private suspend fun write(item: MediaItem, source: File, copy: File) {
        val part = File(folder, copy.name + ".part")
        withContext(Dispatchers.IO) {
            folder.mkdirs()
            val bytes = ((item.duration ?: 0.0) * BITRATE / 8).toLong()
            if (folder.usableSpace < bytes + SPARE_BYTES) throw IOException("not enough room for a light copy")
        }
        Wakefulness.copying.value = true
        val begun = System.currentTimeMillis()
        try {
            encode(source, part)
            withContext(Dispatchers.IO) {
                if (!part.renameTo(copy)) throw IOException("could not keep ${copy.name}")
            }
            Log.i(TAG, "${source.name}: light copy in ${System.currentTimeMillis() - begun} ms, ${copy.length() / 1_000_000} MB for ${item.duration} s")
        } finally {
            part.delete()
            Wakefulness.copying.value = false
        }
    }

    /** Runs on the main thread, as Transformer asks; its work is on threads of its own. */
    @OptIn(UnstableApi::class)
    private suspend fun encode(source: File, target: File) {
        val done = CompletableDeferred<Unit>()
        val encoder = DefaultEncoderFactory.Builder(context)
            .setRequestedVideoEncoderSettings(
                VideoEncoderSettings.Builder().setBitrate(BITRATE).setiFrameIntervalSeconds(KEYFRAME_SECONDS).build(),
            )
            .build()
        val transformer = Transformer.Builder(context)
            .setVideoMimeType(MimeTypes.VIDEO_H264)
            .setEncoderFactory(encoder)
            // Upright in the file: turned by a tag, the engine would turn
            // every frame again on the processor.
            .setPortraitEncodingEnabled(true)
            .addListener(object : Transformer.Listener {
                override fun onCompleted(composition: Composition, result: ExportResult) {
                    done.complete(Unit)
                }

                override fun onError(composition: Composition, result: ExportResult, error: ExportException) {
                    done.completeExceptionally(error)
                }
            })
            .build()
        val video = EditedMediaItem.Builder(PlayerItem.fromUri(Uri.fromFile(source)))
            .setRemoveAudio(true)
            .setEffects(Effects(emptyList(), listOf(Presentation.createForShortSide(SHORT_SIDE))))
            .build()
        val composition = Composition.Builder(EditedMediaItemSequence.Builder(video).build())
            .setHdrMode(Composition.HDR_MODE_TONE_MAP_HDR_TO_SDR_USING_OPEN_GL)
            .build()
        transformer.start(composition, target.absolutePath)
        try {
            val holder = ProgressHolder()
            while (!done.isCompleted) {
                if (transformer.getProgress(holder) == Transformer.PROGRESS_STATE_AVAILABLE) {
                    total = finished + 1 + waiting.size
                    _progress.value = (finished + holder.progress / 100f) / total
                }
                withTimeoutOrNull(500) { done.await() }
            }
            done.await()
        } finally {
            if (!done.isCompleted) transformer.cancel()
        }
    }

    /** Whether [source] is heavy, and in a form the engine cannot play from the video chip. */
    private fun needsCopy(item: MediaItem, source: File): Boolean {
        val tracks = MediaExtractor()
        return try {
            tracks.setDataSource(source.absolutePath)
            val video = (0 until tracks.trackCount).map(tracks::getTrackFormat)
                .firstOrNull { it.getString(MediaFormat.KEY_MIME)?.startsWith("video/") == true } ?: return false
            val transfer = video.number(MediaFormat.KEY_COLOR_TRANSFER)
            val hdr = transfer == MediaFormat.COLOR_TRANSFER_HLG || transfer == MediaFormat.COLOR_TRANSFER_ST2084
            val heavy = hdr || minOf(item.width, item.height) > SHORT_SIDE
            val profile = video.number(MediaFormat.KEY_PROFILE)
            val eightBits = when (video.getString(MediaFormat.KEY_MIME)) {
                MediaFormat.MIMETYPE_VIDEO_AVC -> profile != CodecProfileLevel.AVCProfileHigh10
                MediaFormat.MIMETYPE_VIDEO_HEVC -> profile == null || profile == CodecProfileLevel.HEVCProfileMain
                MediaFormat.MIMETYPE_VIDEO_VP9 -> profile == null || profile == CodecProfileLevel.VP9Profile0
                else -> false
            }
            heavy && (hdr || !eightBits)
        } catch (error: IOException) {
            false
        } finally {
            tracks.release()
        }
    }

    private fun MediaFormat.number(key: String): Int? = if (containsKey(key)) getInteger(key) else null

    /** Named by the file's path, size and time, so a file replaced gets a copy of its own. */
    private fun copyOf(source: File): File {
        val facts = "$RECIPE|${source.path}|${source.length()}|${source.lastModified()}"
        val digest = MessageDigest.getInstance("SHA-256").digest(facts.toByteArray())
        return File(folder, digest.take(12).joinToString("") { "%02x".format(it) } + ".mp4")
    }

    private companion object {
        const val TAG = "concat-light"
        const val FOLDER = "cache/light-copies"

        /** What a copy is written as: changed, every copy is written again. */
        const val RECIPE = "h264-1080-1"
        const val SHORT_SIDE = 1080
        const val BITRATE = 20_000_000

        /** A scrub decodes from the keyframe before it: never more than fifteen frames at 60 a second. */
        const val KEYFRAME_SECONDS = 0.25f

        /** Left free on the phone whatever the copies take. */
        const val SPARE_BYTES = 500_000_000L
    }
}
