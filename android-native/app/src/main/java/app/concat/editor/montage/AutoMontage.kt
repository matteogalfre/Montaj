// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.montage

import android.net.Uri
import app.concat.editor.ConcatApplication
import app.concat.editor.api.Beats
import app.concat.editor.api.ClipKind
import app.concat.editor.api.Commands
import app.concat.editor.api.Marks
import app.concat.editor.media.copyIn
import app.concat.editor.ui.projects.Aspect
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** What a montage is made of and how. */
data class MontageChoice(
    val name: String,
    /** The videos and photos, in the order they play. */
    val pictures: List<Uri>,
    val song: Uri,
    val aspect: Aspect,
    /** How long it runs; the whole song when none. */
    val seconds: Double?,
    val marks: Marks,
    /** The videos' own sound under the song. */
    val keepSound: Boolean,
)

/** What is being done, for the person waiting. */
sealed interface MontageStep {
    data class Adding(val at: Int, val of: Int) : MontageStep
    data class Listening(val fraction: Float) : MontageStep
    data object Arranging : MontageStep
}

/** The project made; [onBeat] is false when the song had no beat to follow. */
data class Montage(val path: String, val onBeat: Boolean)

/**
 * Videos and a song made into a project of its own, cut to the song's
 * beat: an ordinary project, every clip of it there to change. Nothing of
 * it is left behind when it does not work or is given up.
 */
suspend fun makeMontage(app: ConcatApplication, choice: MontageChoice, step: (MontageStep) -> Unit): Montage {
    val api = app.api
    val copied = ArrayList<File>()
    var path: String? = null
    var done = false
    suspend fun bring(uri: Uri): File = withContext(Dispatchers.IO) { app.copyIn(uri) }.also { copied += it }
    try {
        val files = choice.pictures.size + 1
        step(MontageStep.Adding(1, files))
        val song = bring(choice.song)
        val project = api.createProject(app.projectsDir.absolutePath, choice.name, choice.aspect.width, choice.aspect.height, 30)
        path = project
        val songId = api.importId(project, song)
        val ids = choice.pictures.mapIndexed { at, uri ->
            step(MontageStep.Adding(at + 2, files))
            api.importId(project, bring(uri))
        }
        api.apply(project, Commands.addClipsInSequence(ids, 0.0))
        var view = api.apply(project, Commands.addClipsInSequence(listOf(songId), 0.0))
        fun songClip() = view.clips.first { it.mediaId == songId }
        if (!choice.keepSound) {
            val loud = view.clips.filter { it.kind == ClipKind.Video }
            if (loud.isNotEmpty()) {
                view = api.apply(project, Commands.batch(loud.map { Commands.updateClip(it.id, JSONObject().put("muted", true)) }))
            }
        }
        val wanted = choice.seconds
        if (wanted != null && songClip().duration > wanted) {
            view = api.apply(project, Commands.trimClip(songClip().id, "end", wanted - songClip().duration, ripple = false))
        }
        step(MontageStep.Listening(0f))
        val beats = api.beatsFind(project, songId) { step(MontageStep.Listening(it)) }
        val onBeat = beats.of(songClip()).size >= FEWEST_BEATS
        if (onBeat) {
            step(MontageStep.Arranging)
            api.beatsArrange(project, songClip().id, choice.marks, fit = true)
        }
        api.close(project, save = true)
        done = true
        return Montage(project, onBeat)
    } finally {
        if (!done) {
            withContext(NonCancellable + Dispatchers.IO) {
                path?.let { made ->
                    runCatching { api.close(made, save = false) }
                    File(made).deleteRecursively()
                }
                copied.forEach { it.delete() }
            }
        }
    }
}

/** Fewer beats than this in what plays of a song are no rhythm to cut to. */
private const val FEWEST_BEATS = 4
