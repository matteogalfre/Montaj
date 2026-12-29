// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.montage

import android.content.Context
import app.concat.editor.R
import app.concat.editor.api.Clip
import app.concat.editor.api.ClipKind
import app.concat.editor.api.Commands
import app.concat.editor.api.ConcatApi
import app.concat.editor.api.Marks
import app.concat.editor.api.ProjectView
import app.concat.editor.api.objects
import kotlin.math.abs
import org.json.JSONArray
import org.json.JSONObject

/** The shelves the ready-made templates are sorted on. */
enum class LookGroup(val wire: String, val title: Int) {
    Vlog("vlog", R.string.phoneLooks_groupVlog),
    Travel("travel", R.string.phoneLooks_groupTravel),
    Beat("beat", R.string.phoneLooks_groupBeat),
    Memories("memories", R.string.phoneLooks_groupMemories),
}

/** A transition on some of the cuts. */
data class LookCut(val id: String, val seconds: Double)

/**
 * A ready-made template: what is laid over any number of videos and photos
 * once they are in order. It names no file and no count, so it fits
 * whatever is picked; `assets/looks/looks.json` holds them all.
 */
data class Look(
    val id: String,
    val group: LookGroup,
    val marks: Marks,
    /** How long each picture stays up when there is no song to cut to. */
    val seconds: Double,
    /** Filters and effects over all of it. */
    val over: List<JSONObject>,
    /** Effects of a shot's own, in turn from the first. */
    val hits: List<List<JSONObject>>,
    /** Slow zooms, from one scale to another, in turn. */
    val zooms: List<Pair<Double, Double>>,
    /** What is on the cuts, in turn; none is a plain cut. */
    val cuts: List<LookCut?>,
    val title: JSONObject,
    val fadesOut: Boolean,
    /** Made for somebody talking: the pauses cut out, the words on screen, no beat to follow. */
    val talks: Boolean,
) {
    val poster get() = "looks/$id.jpg"

    val name: Int
        get() = when (id) {
            "vlog" -> R.string.phoneLooks_vlog
            "travel" -> R.string.phoneLooks_travel
            "dive" -> R.string.phoneLooks_dive
            "sunset" -> R.string.phoneLooks_sunset
            "roadtrip" -> R.string.phoneLooks_roadtrip
            "zooms" -> R.string.phoneLooks_zooms
            "flashes" -> R.string.phoneLooks_flashes
            "glitch" -> R.string.phoneLooks_glitch
            "shake" -> R.string.phoneLooks_shake
            "super8" -> R.string.phoneLooks_super8
            "cassette" -> R.string.phoneLooks_cassette
            "gentle" -> R.string.phoneLooks_gentle
            "album" -> R.string.phoneLooks_album
            "mono" -> R.string.phoneLooks_mono
            else -> R.string.mediaPane_templates
        }

    companion object {
        fun from(json: JSONObject) = Look(
            id = json.getString("id"),
            group = LookGroup.entries.first { it.wire == json.getString("group") },
            marks = when (json.getString("pace")) {
                "fast" -> Marks.Every
                "calm" -> Marks.Bar
                else -> Marks.Auto
            },
            seconds = json.getDouble("seconds"),
            over = json.getJSONArray("look").objects(),
            hits = json.optJSONArray("hits")?.let { all -> List(all.length()) { all.getJSONArray(it).objects() } }.orEmpty(),
            zooms = json.getJSONArray("zoom").let { all -> List(all.length()) { all.getJSONArray(it).let { z -> z.getDouble(0) to z.getDouble(1) } } },
            cuts = json.getJSONArray("cuts").let { all -> List(all.length()) { all.optJSONObject(it)?.let { c -> LookCut(c.getString("id"), c.getDouble("seconds")) } } },
            title = json.getJSONObject("title"),
            fadesOut = !json.isNull("end"),
            talks = json.optBoolean("talk"),
        )
    }
}

/** Every ready-made template, in the order they are shown. */
fun Context.looks(): List<Look> =
    JSONArray(assets.open("looks/looks.json").bufferedReader().use { it.readText() }).objects().map(Look::from)

/** The videos and photos of a montage, in the order they play. */
fun ProjectView.shots(): List<Clip> = clips.filter { it.kind == ClipKind.Video || it.kind == ClipKind.Image }.sortedBy { it.start }

/**
 * [look] laid over the shots of [project], which are in their places by
 * now, with [title] at the start unless it is blank. All of it is ordinary
 * clips and effects, there to change or take off.
 */
suspend fun dress(api: ConcatApi, project: String, shots: List<Clip>, look: Look, title: String, song: Clip?) {
    if (shots.isEmpty()) return
    // Every shot covers the frame; its zoom starts from the size that takes.
    val framedView = api.apply(project, Commands.batch(shots.map { Commands.fillFrame(it.id, it.start) }))
    val framed = framedView.shots()
    val changes = ArrayList<JSONObject>()
    framed.forEachIndexed { at, shot ->
        look.hits.turn(at)?.takeIf { it.isNotEmpty() }?.let { changes += Commands.updateClip(shot.id, JSONObject().put("videoEffects", JSONArray(it))) }
        look.zooms.turn(at)?.let { (from, to) ->
            changes += Commands.setClipKey(shot.id, "scale", 0.0, shot.scale * from)
            changes += Commands.setClipKey(shot.id, "scale", 1.0, shot.scale * to)
        }
        val cut = if (at == 0) null else look.cuts.turn(at - 1)
        if (cut != null) {
            // A transition never eats more than half of either shot.
            val room = minOf(shot.duration, framed[at - 1].duration) * 0.5
            val seconds = minOf(cut.seconds, room)
            val touching = shot.start - framed[at - 1].end < 0.05
            if (touching && seconds >= SHORTEST_CUT) changes += Commands.addTransitionClip(cut.id, cut.id.nameOfPackage(), shot.start - seconds / 2, seconds)
        }
    }
    val last = framed.last()
    if (look.fadesOut) {
        val seconds = minOf(0.8, last.duration / 2)
        changes += Commands.updateClip(last.id, JSONObject().put("motion", JSONObject().put("out", move("fade", seconds))))
    }
    if (song != null) changes += Commands.updateClip(song.id, JSONObject().put("fadeOut", minOf(1.5, song.duration / 4)))
    if (changes.isNotEmpty()) api.apply(project, Commands.batch(changes))
    val start = framed.first().start
    for (effect in look.over) {
        val id = effect.getString("id")
        val laid = api.apply(project, Commands.addLayerClip(id, id.nameOfPackage(), start, last.end - start)).createdId ?: continue
        api.apply(project, Commands.updateClip(laid, JSONObject().put("videoEffects", JSONArray().put(effect))))
    }
    val words = title.trim().let { if (look.talks) it.folded() else it }
    if (words.isEmpty()) return
    val length = minOf(if (look.talks) HOOK_SECONDS else TITLE_SECONDS, last.end - start)
    val view = api.apply(project, Commands.addTextClip(start, titleStyle(look.title, words, framedView.width, framedView.height), length, offsetY = look.title.getDouble("y")))
    view.createdId?.let { id ->
        val motion = JSONObject().put("in", move(look.title.getString("in"), if (look.talks) 0.15 else 0.4)).put("out", move(look.title.getString("out"), 0.4))
        api.apply(project, Commands.updateClip(id, JSONObject().put("motion", motion)))
    }
}

/** The words in the look's face, as large as it asks for unless they would leave the frame. */
private fun titleStyle(title: JSONObject, words: String, width: Int, height: Int): JSONObject {
    val upper = title.getString("textCase") == "upper"
    val tracking = title.getDouble("tracking")
    val longest = words.lines().maxOf { it.length }
    // Letters are about this wide for their height, whatever the face.
    val letter = if (upper) 0.72 else 0.58
    val widest = (0.84 * width / height - longest * tracking) / (longest * letter)
    return JSONObject()
        .put("content", words).put("fontFamily", title.getString("fontFamily")).put("fontWeight", title.getDouble("fontWeight"))
        .put("color", title.getString("color")).put("textCase", title.getString("textCase")).put("tracking", tracking)
        .put("fontSize", minOf(title.getDouble("size"), widest.coerceAtLeast(0.02)))
        .apply {
            val plate = title.optString("plate")
            put("shadow", plate.isEmpty())
            if (plate.isNotEmpty()) put("background", plate).put("backgroundPaddingX", 0.016).put("backgroundPaddingY", 0.012).put("backgroundRadius", 0.012)
        }
}

/** A line too long to be read at a glance, on two of about the same length. */
private fun String.folded(): String {
    if (length <= LONGEST_LINE) return this
    val at = indices.filter { this[it] == ' ' }.minByOrNull { abs(it - length / 2) } ?: return this
    return take(at) + "\n" + drop(at + 1)
}

private fun move(kind: String, seconds: Double) = JSONObject().put("kind", kind).put("seconds", seconds)

private fun <T> List<T>.turn(at: Int): T? = if (isEmpty()) null else this[at % size]

/** What a package's clip is called on the timeline: its id, in words. */
private fun String.nameOfPackage() = substringAfter('.').removeSuffix("-transition").replace('-', ' ').replaceFirstChar { it.uppercase() }

private const val TITLE_SECONDS = 2.5

/** Over somebody talking the title is what stops a thumb: it is there at once and stays to be read. */
private const val HOOK_SECONDS = 3.5

/** As many letters of a hook as are read at once on a phone. */
private const val LONGEST_LINE = 18

/** A transition shorter than this is only a stutter. */
private const val SHORTEST_CUT = 0.12
