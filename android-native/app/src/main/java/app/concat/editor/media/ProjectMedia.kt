// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.media

import android.util.Log
import java.io.File
import java.io.IOException
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/*
 * The copies the app made of a project's files, which go when the project
 * does. A copy may serve several projects - a duplicate names the same
 * files - so it goes with the last of them.
 */

/**
 * The files in [mediaDir] that [project] names and none of [others] does.
 * Empty when any of them cannot be read: a file kept for nothing costs
 * room, one deleted by mistake is somebody's footage. Blocks; off the main
 * thread.
 */
fun copiesOnlyOf(project: File, others: Collection<File>, mediaDir: File): List<File> = try {
    val home = mediaDir.canonicalFile
    val own = wordsIn(project).map(::File).filter { it.isAbsolute && it.canonicalFile.parentFile == home && it.isFile }.distinctBy { it.name }
    if (own.isEmpty()) {
        own
    } else {
        // By name alone, wherever the path leads: the more is taken for in
        // use the better.
        val used = others.filter { it.canonicalFile != project.canonicalFile }.flatMapTo(HashSet()) { other -> wordsIn(other).map { File(it).name } }
        own.filter { it.name !in used }
    }
} catch (error: IOException) {
    Log.w(TAG, "a project does not read; its neighbours' files are kept", error)
    emptyList()
} catch (error: JSONException) {
    Log.w(TAG, "a project does not read; its neighbours' files are kept", error)
    emptyList()
}

/** Every text in a project's own files, the save before and the copy as last opened too. */
private fun wordsIn(project: File): Set<String> {
    val all = project.listFiles() ?: throw IOException("${project.name} does not list")
    // A folder with none of these is no project, and names nothing.
    val files = all.filter { it.isFile && !it.name.startsWith(".") && it.extension != "lock" && (".concat" in it.name || it.extension == "json") }
    val words = HashSet<String>()
    fun gather(value: Any?) {
        when (value) {
            is String -> words += value
            is JSONObject -> value.keys().forEach { gather(value.get(it)) }
            is JSONArray -> for (at in 0 until value.length()) gather(value.get(at))
        }
    }
    files.forEach { gather(JSONObject(it.readText())) }
    return words
}

private const val TAG = "concat-media"
