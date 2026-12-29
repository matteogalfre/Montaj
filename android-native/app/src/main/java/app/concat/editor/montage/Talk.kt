// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.montage

import app.concat.editor.R
import app.concat.editor.api.ClipKind
import app.concat.editor.api.Commands
import app.concat.editor.api.ConcatApi
import app.concat.editor.api.ProjectView
import kotlin.math.ceil
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import org.json.JSONObject

/**
 * Somebody talking, cut the way it is done on a phone today: no pause left
 * in, the frame a little closer on every other cut, the words as large as
 * they are said, and any song far under the voice. What nobody speaks in
 * is kept short, to be seen between two sentences. What could not be done
 * comes back, to be told.
 */
suspend fun makeTalk(
    api: ConcatApi, project: String, placed: ProjectView, choice: MontageChoice, look: Look, songId: String?, step: (MontageStep) -> Unit,
): Int? {
    var view = placed
    step(MontageStep.Hearing(0f))
    var job: String? = null
    val (spoken, words) = try {
        api.talkHear(project, choice.model, { job = it }) { step(MontageStep.Hearing(it)) }
    } catch (error: Throwable) {
        // Given up on, the listening must not go on under a project that is gone.
        withContext(NonCancellable) { job?.let { runCatching { api.talkCancel(it) } } }
        throw error
    }
    step(MontageStep.Arranging)
    // Sound off the shots nobody speaks in would jump at each cut; it stays, under the voice.
    val silent = view.shots().filter { it.mediaId !in spoken }
    val changes = silent.filter { it.kind == ClipKind.Video && spoken.isNotEmpty() }
        .map { Commands.updateClip(it.id, JSONObject().put("volume", ASIDE)) }
        .plus(silent.filter { it.duration > look.seconds }.map { Commands.trimClip(it.id, "end", look.seconds - it.duration, ripple = true) })
    if (changes.isNotEmpty()) view = api.apply(project, Commands.batch(changes))
    if (spoken.isNotEmpty()) view = api.talkTighten(project, choice.model, SHORTEST_PAUSE, KEPT_PAUSE)
    // The song comes last, so its own voices are never taken for somebody talking.
    if (songId != null) {
        val end = view.shots().maxOf { it.end }
        view = api.apply(project, Commands.addClipsInSequence(listOf(songId), 0.0))
        view.clips.firstOrNull { it.mediaId == songId }?.let { music ->
            val quiet = Commands.updateClip(music.id, JSONObject().put("volume", if (spoken.isEmpty()) 1.0 else UNDER))
            val fit = if (music.duration > end) listOf(Commands.trimClip(music.id, "end", end - music.duration, ripple = false)) else emptyList()
            view = api.apply(project, Commands.batch(fit + quiet))
        }
    }
    // Said in one breath, a long sentence is cut too: closer half way, the voice running on.
    val turns = view.shots().filter { it.mediaId in spoken && it.duration > LONGEST_SHOT }.flatMap { shot ->
        val parts = ceil(shot.duration / LONGEST_SHOT).toInt()
        // From the end, so the clip named is still the one that is cut.
        (parts - 1 downTo 1).map { Commands.splitClips(listOf(shot.id), shot.start + shot.duration * it / parts) }
    }
    if (turns.isNotEmpty()) view = api.apply(project, Commands.batch(turns))
    dress(api, project, view.shots(), look, choice.title, view.clips.firstOrNull { it.mediaId == songId })
    if (choice.model != null && words > 0) api.talkCaptions(project, choice.model, "concat.punch", "medium", CAPTIONS_AT)
    return when {
        spoken.isEmpty() -> R.string.phoneVlog_nobody
        choice.model != null && words == 0 -> R.string.phoneCaptions_nothingSaid
        else -> null
    }
}

/** A silence longer than this goes, in seconds; shorter is only how people talk. */
private const val SHORTEST_PAUSE = 0.35

/** What is left of it on each side, so no word is clipped. */
private const val KEPT_PAUSE = 0.1

/** The picture changes at least this often while somebody talks, in seconds. */
private const val LONGEST_SHOT = 4.0

/** How loud a song is under somebody talking. */
private const val UNDER = 0.12

/** How loud the shots nobody speaks in are among those somebody does. */
private const val ASIDE = 0.35

/** How far under the middle the words sit: above what TikTok, Reels and Shorts write over the foot of the picture. */
private const val CAPTIONS_AT = 0.2
