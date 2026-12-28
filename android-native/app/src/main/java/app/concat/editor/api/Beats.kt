// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.api

import org.json.JSONObject

/** Which of a song's beats an edit follows, as the API names them. */
enum class Marks(val wire: String) {
    /** A pace picked by the song and how many clips there are. */
    Auto("zoom"),
    Every("every"),
    Second("second"),
    Bar("bar"),
}

/** A beat on the timeline; [bar] when a bar starts on it. */
data class Beat(val time: Double, val bar: Boolean)

/** A file's beats (`beats.done`), in seconds of the file. */
class Beats(val tempo: Double?, private val beats: List<Beat>) {
    /** Those [clip] plays, where it plays them; none along a speed curve, whose beats would be marked in the wrong place. */
    fun of(clip: Clip): List<Beat> {
        if (clip.speedCurve != null || clip.speed <= 0) return emptyList()
        val to = clip.sourceStart + clip.duration * clip.speed
        return beats.filter { it.time >= clip.sourceStart && it.time < to }
            .map { Beat(clip.start + (it.time - clip.sourceStart) / clip.speed, it.bar) }
    }

    companion object {
        fun from(event: JSONObject): Beats {
            val times = event.optJSONArray("beats")
            val bars = event.optJSONArray("bars")?.let { list -> (0 until list.length()).map { list.getInt(it) }.toSet() }.orEmpty()
            return Beats(
                tempo = if (event.isNull("tempo")) null else event.optDouble("tempo"),
                beats = (0 until (times?.length() ?: 0)).map { Beat(times!!.getDouble(it), it in bars) },
            )
        }
    }
}

/** One point of a speed curve: [at] `0..=1` into the clip, the speed there, and how fast it changes there. */
data class SpeedPoint(val at: Double, val speed: Double, val slope: Double? = 0.0) {
    fun toJson(): JSONObject = JSONObject().put("at", at).put("speed", speed).put("slope", slope ?: 0.0)
}
