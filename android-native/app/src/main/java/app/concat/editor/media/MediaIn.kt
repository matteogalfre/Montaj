// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.media

import android.content.Context
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Log
import app.concat.editor.R
import app.concat.editor.concat
import app.concat.editor.ui.projects.Aspect
import java.io.File
import java.io.IOException

/*
 * Files from outside the app, picked or shared to it: the engine reads
 * paths, not content URIs, so each is copied into the app's storage unless
 * it can be read where it is ([bringIn]).
 */

/** [uri]'s file copied into the app's storage. Blocks; off the main thread. */
fun Context.copyIn(uri: Uri): File {
    val name = nameOf(uri) ?: "picked-${System.currentTimeMillis()}"
    // Each pick its own file: two picks of one name are two files.
    val target = File(concat.mediaDir, "${System.currentTimeMillis()}-${name.replace('/', '_')}")
    val input = try {
        contentResolver.openInputStream(uri)
    } catch (error: SecurityException) {
        // Lent for a while, by a share say, and taken back since.
        throw IOException(getString(R.string.phoneShare_noAccess), error)
    } ?: throw IOException("The provider would not open $uri")
    try {
        input.use { stream -> target.outputStream().use { stream.copyTo(it, 1 shl 20) } }
    } catch (error: IOException) {
        // Half a file is no file: the phone is full, most likely.
        target.delete()
        throw error
    }
    return target
}

/** What the provider calls [uri]'s file. */
fun Context.nameOf(uri: Uri): String? = try {
    contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
        if (it.moveToFirst()) it.getString(0) else null
    }
} catch (error: Exception) {
    Log.w("concat-media", "no name for a picked file", error)
    null
}

/** Whether [uri] is a sound rather than a picture. */
fun Context.isSound(uri: Uri): Boolean = contentResolver.getType(uri)?.startsWith("audio/") == true

/** The frame that suits [uris]: the shape of the first video among them, as it is shown. */
fun Context.aspectOf(uris: List<Uri>): Aspect? {
    val video = uris.firstOrNull { contentResolver.getType(it)?.startsWith("video/") == true } ?: return null
    val reader = MediaMetadataRetriever()
    return try {
        reader.setDataSource(this, video)
        fun number(key: Int) = reader.extractMetadata(key)?.toIntOrNull() ?: 0
        val turned = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION) % 180 != 0
        val across = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)
        val down = number(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)
        val (width, height) = if (turned) down to across else across to down
        when {
            width <= 0 || height <= 0 -> null
            width > height * 1.1 -> Aspect.Landscape
            height > width * 1.1 -> Aspect.Portrait
            else -> Aspect.Square
        }
    } catch (error: Exception) {
        Log.w("concat-media", "no size for a picked video", error)
        null
    } finally {
        reader.release()
    }
}
