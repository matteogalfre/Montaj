// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.montage

import android.net.Uri
import app.concat.editor.ConcatApplication
import app.concat.editor.R
import app.concat.editor.api.Beats
import app.concat.editor.api.ClipKind
import app.concat.editor.api.Commands
import app.concat.editor.api.Marks
import app.concat.editor.media.bringIn
import app.concat.editor.media.discard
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
    /** What it is cut to; none for a [look] laid at its own pace. */
    val song: Uri?,
    val aspect: Aspect,
    /** How long it runs; the whole song when none. */
    val seconds: Double?,
    val marks: Marks,
    /** The videos' own sound under the song. */
    val keepSound: Boolean,
    /** The ready-made template laid over it. */
    val look: Look? = null,
    /** The words at the start of a [look]. */
    val title: String = "",
    /** The speech model that writes down what is said, for a [look] that talks; no captions without. */
    val model: String? = null,
)

/** The models worth having for a talk, the best first: the only one that times a word finely enough to cut an "um", then a light one. */
val TALK_MODELS = listOf("parakeet-tdt-0.6b-v3", "base")

/** What is being done, for the person waiting. */
sealed interface MontageStep {
    data class Adding(val at: Int, val of: Int) : MontageStep
    data class Listening(val fraction: Float) : MontageStep
    /** To what is said, not to a song. */
    data class Hearing(val fraction: Float) : MontageStep
    data object Arranging : MontageStep
}

/** The project made; [note] says what could not be done of it, if anything. */
data class Montage(val path: String, val note: Int? = null)

/**
 * Videos and a song made into a project of its own, cut to the song's
 * beat: an ordinary project, every clip of it there to change. Nothing of
 * it is left behind when it does not work or is given up.
 */
suspend fun makeMontage(app: ConcatApplication, choice: MontageChoice, step: (MontageStep) -> Unit): Montage {
    val api = app.api
    // The gallery's own files may be among them: [discard] knows.
    val copied = ArrayList<File>()
    var path: String? = null
    var done = false
    suspend fun bring(uri: Uri): File = withContext(Dispatchers.IO) { app.bringIn(uri) }.also { copied += it }
    try {
        val files = choice.pictures.size + if (choice.song != null) 1 else 0
        step(MontageStep.Adding(1, files))
        val song = choice.song?.let { bring(it) }
        val project = api.createProject(app.projectsDir.absolutePath, choice.name, choice.aspect.width, choice.aspect.height, 30)
        path = project
        val songId = song?.let { api.importId(project, it) }
        val ids = choice.pictures.mapIndexed { at, uri ->
            step(MontageStep.Adding(at + files - choice.pictures.size + 1, files))
            api.importId(project, bring(uri))
        }
        var view = api.apply(project, Commands.addClipsInSequence(ids, 0.0))
        if (choice.look?.talks == true) {
            val note = makeTalk(api, project, view, choice, choice.look, songId, step)
            api.close(project, save = true)
            done = true
            return Montage(project, note)
        }
        if (songId != null) view = api.apply(project, Commands.addClipsInSequence(listOf(songId), 0.0))
        fun songClip() = view.clips.firstOrNull { it.mediaId == songId }
        if (!choice.keepSound) {
            val loud = view.clips.filter { it.kind == ClipKind.Video }
            if (loud.isNotEmpty()) {
                view = api.apply(project, Commands.batch(loud.map { Commands.updateClip(it.id, JSONObject().put("muted", true)) }))
            }
        }
        suspend fun songTo(seconds: Double?) {
            val music = songClip() ?: return
            if (seconds != null && music.duration > seconds) {
                view = api.apply(project, Commands.trimClip(music.id, "end", seconds - music.duration, ripple = false))
            }
        }
        songTo(choice.seconds)
        var onBeat = false
        songClip()?.let { music ->
            step(MontageStep.Listening(0f))
            val beats = api.beatsFind(project, music.mediaId) { step(MontageStep.Listening(it)) }
            onBeat = beats.of(music).size >= FEWEST_BEATS
        }
        step(MontageStep.Arranging)
        val music = songClip()
        if (onBeat && music != null) {
            view = api.beatsArrange(project, music.id, choice.marks, fit = true, atLeast = choice.look?.let { it.seconds * 0.6 })
        } else if (choice.look != null) {
            // Nothing to cut to: each at the template's own pace, and the song no longer than they are.
            val long = view.shots().filter { it.duration > choice.look.seconds }
            if (long.isNotEmpty()) {
                view = api.apply(project, Commands.batch(long.map { Commands.trimClip(it.id, "end", choice.look.seconds - it.duration, ripple = true) }))
            }
            songTo(view.shots().maxOfOrNull { it.end })
        }
        choice.look?.let { dress(api, project, view.shots(), it, choice.title, songClip()) }
        api.close(project, save = true)
        done = true
        return Montage(project, if (onBeat || choice.song == null) null else R.string.phoneMontage_noBeat)
    } finally {
        if (!done) {
            withContext(NonCancellable + Dispatchers.IO) {
                path?.let { made ->
                    runCatching { api.close(made, save = false) }
                    File(made).deleteRecursively()
                }
                copied.forEach(app::discard)
            }
        }
    }
}

/** Fewer beats than this in what plays of a song are no rhythm to cut to. */
private const val FEWEST_BEATS = 4
