// SPDX-License-Identifier: AGPL-3.0-or-later

package app.concat.editor.media

import android.Manifest
import android.content.ContentUris
import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Log
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import app.concat.editor.concat
import java.io.File

/*
 * The phone's own files, read where they are. A minute of 4K is hundreds of
 * megabytes: copied into the app it takes a while and fills the phone, for
 * the same footage twice. With leave to read the gallery nothing is copied;
 * without it, or for a file that is not on the phone, it is, as before.
 */

/** What a file is, as the phone sorts its own, and the leave each takes. */
private enum class Shelf(val type: String, val leave: String) {
    Videos("video/", "android.permission.READ_MEDIA_VIDEO"),
    Pictures("image/", "android.permission.READ_MEDIA_IMAGES"),
    Sounds("audio/", "android.permission.READ_MEDIA_AUDIO"),
    ;

    val leaves get() = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) leave else Manifest.permission.READ_EXTERNAL_STORAGE
    val table: Uri
        get() = when (this) {
            Videos -> MediaStore.Video.Media.EXTERNAL_CONTENT_URI
            Pictures -> MediaStore.Images.Media.EXTERNAL_CONTENT_URI
            Sounds -> MediaStore.Audio.Media.EXTERNAL_CONTENT_URI
        }
}

private const val PREFS = "gallery"
private const val COPIES = "copies"
private fun Context.choices() = getSharedPreferences(PREFS, Context.MODE_PRIVATE)

/** Whether every file is copied in all the same, for projects that outlive the gallery's own. */
var Context.keepsCopies: Boolean
    get() = choices().getBoolean(COPIES, false)
    set(value) = choices().edit().putBoolean(COPIES, value).apply()

/** [uri]'s file: the phone's own where it can be read there, a copy in the app's storage otherwise. Blocks. */
fun Context.bringIn(uri: Uri): File = original(uri) ?: copyIn(uri)

/** Deletes [file] if it is a copy of the app's own. The gallery's files are never this app's to delete. */
fun Context.discard(file: File) {
    if (file.canonicalFile.parentFile == concat.mediaDir.canonicalFile) file.delete()
}

/** The file on the phone [uri] stands for, when that is known for sure and can be read by its path. */
private fun Context.original(uri: Uri): File? = try {
    val type = contentResolver.getType(uri).orEmpty()
    val shelf = Shelf.entries.firstOrNull { type.startsWith(it.type) }
    // Direct paths came with Android 11.
    if (shelf == null || keepsCopies || Build.VERSION.SDK_INT < Build.VERSION_CODES.R || !has(shelf)) null
    else rowOf(uri)?.let { row ->
        val path = ask(ContentUris.withAppendedId(shelf.table, row), MediaStore.MediaColumns.DATA)
        val size = ask(uri, OpenableColumns.SIZE)?.toLongOrNull()
        // The size is what says that it is the same file.
        path?.let(::File)?.takeIf { size != null && size > 0 && it.length() == size && it.canRead() }
    }
} catch (error: Exception) {
    Log.w("concat-media", "copied: its own path is not known", error)
    null
}

/** The row of the phone's own list of media [uri] is, if it is one. */
private fun rowOf(uri: Uri): Long? = when (uri.authority) {
    MediaStore.AUTHORITY -> uri.lastPathSegment.takeIf { "picker" !in uri.pathSegments.firstOrNull().orEmpty() || LOCAL_PICKER in uri.pathSegments }
    "com.android.providers.media.documents" -> DocumentsContract.getDocumentId(uri).substringAfter(':')
    else -> null
}?.toLongOrNull()

private fun Context.ask(uri: Uri, column: String): String? =
    contentResolver.query(uri, arrayOf(column), null, null, null)?.use { if (it.moveToFirst()) it.getString(0) else null }

private fun Context.has(shelf: Shelf) = checkSelfPermission(shelf.leaves) == PackageManager.PERMISSION_GRANTED

/**
 * Runs what it is given once the phone has been asked, one time only, for
 * leave to read its videos and photos, or its [sounds]: then nothing picked
 * has to be copied. Whatever the answer, it runs.
 */
@Composable
fun rememberGallery(sounds: Boolean = false): (() -> Unit) -> Unit {
    val context = LocalContext.current
    var then by remember { mutableStateOf<(() -> Unit)?>(null) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        then?.invoke()
        then = null
    }
    return { run ->
        val shelves = if (sounds) listOf(Shelf.Sounds) else listOf(Shelf.Videos, Shelf.Pictures)
        val asked = "asked.$sounds"
        val needless = Build.VERSION.SDK_INT < Build.VERSION_CODES.R || context.keepsCopies || shelves.all { context.has(it) }
        if (needless || context.choices().getBoolean(asked, false)) {
            run()
        } else {
            context.choices().edit().putBoolean(asked, true).apply()
            then = run
            ask.launch(shelves.map { it.leaves }.distinct().toTypedArray())
        }
    }
}

/** What Android's photo picker calls the photos and videos on the phone itself, rather than in a cloud. */
private const val LOCAL_PICKER = "com.android.providers.media.photopicker"
