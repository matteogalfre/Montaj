// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.ui.editor

import androidx.annotation.StringRes
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.drag
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import app.concat.editor.R
import app.concat.editor.api.Clip
import app.concat.editor.api.SpeedPoint
import app.concat.editor.ui.components.ChoiceChip
import app.concat.editor.ui.components.GhostButton
import app.concat.editor.ui.components.PanelLabel
import app.concat.editor.ui.theme.ConcatColors
import app.concat.editor.ui.theme.ConcatType
import app.concat.editor.ui.theme.Radii
import app.concat.editor.ui.theme.Spacing
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.ln
import kotlin.math.pow

/** The ready-made curves, the same as the window's (`speed_ramp.rs`). */
private enum class SpeedPreset(@StringRes val label: Int, vararg places: Pair<Double, Double>) {
    Montage(R.string.speedRamp_montage, 0.0 to 1.0, 0.25 to 3.0, 0.5 to 0.5, 0.75 to 3.0, 1.0 to 1.0),
    Hero(R.string.speedRamp_hero, 0.0 to 2.5, 0.35 to 1.0, 0.5 to 0.5, 0.65 to 1.0, 1.0 to 2.5),
    Bullet(R.string.speedRamp_bullet, 0.0 to 4.0, 0.4 to 0.3, 0.6 to 0.3, 1.0 to 4.0),
    JumpCut(R.string.speedRamp_jumpCut, 0.0 to 1.0, 0.45 to 1.0, 0.5 to 8.0, 0.55 to 1.0, 1.0 to 1.0),
    FlashIn(R.string.speedRamp_flashIn, 0.0 to 8.0, 0.25 to 4.0, 0.5 to 1.0, 1.0 to 1.0),
    FlashOut(R.string.speedRamp_flashOut, 0.0 to 1.0, 0.5 to 1.0, 0.75 to 4.0, 1.0 to 8.0);

    val points = places.map { (at, speed) -> SpeedPoint(at, speed) }

    fun matches(others: List<SpeedPoint>) = points.size == others.size &&
        points.zip(others).all { (a, b) -> abs(a.at - b.at) < 1e-3 && abs(a.speed - b.speed) < 1e-3 }
}

/** Doublings each side of 1x the graph shows: 1/8x to 8x. */
private const val OCTAVES = 3.0

/** The least room a point keeps from its neighbours. */
private const val GAP = 0.02

private fun heightOf(speed: Double) = ((ln(speed) / ln(2.0) + OCTAVES) / (2 * OCTAVES)).coerceIn(0.0, 1.0)
private fun speedAt(height: Double) = 2.0.pow(height.coerceIn(0.0, 1.0) * 2 * OCTAVES - OCTAVES)

/**
 * The speed through the clip: presets, and the graph itself. A finger on a
 * point drags it, a finger on the graph puts one down; each lift is one
 * undo step. [kinds] is the choice between one pace and a curve; what is
 * known of the point in hand sits beside it, as the panel has no height
 * left under the graph.
 */
@Composable
fun SpeedCurveEditor(clip: Clip, onApply: (List<SpeedPoint>) -> Unit, kinds: @Composable () -> Unit) {
    val held = clip.speedCurve ?: return
    var points by remember(clip.id, held) { mutableStateOf(held) }
    var chosen by remember(clip.id) { mutableStateOf<Int?>(null) }
    val apply by rememberUpdatedState(onApply)
    val shown by rememberUpdatedState(points)
    fun set(next: List<SpeedPoint>) {
        points = next
        apply(next)
    }
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.sm)) {
        kinds()
        val index = chosen?.takeIf { it in points.indices }
        if (index == null) {
            PanelLabel(stringResource(R.string.phonePanels_duration, "%.1f".format(clip.duration), "%.2f".format(clip.speed)), Modifier.weight(1f))
        } else {
            Text("%.2fx".format(points[index].speed), style = ConcatType.timecode, color = ConcatColors.accent, modifier = Modifier.weight(1f))
            if (index != 0 && index != points.lastIndex) {
                GhostButton(
                    stringResource(R.string.phoneEditor_speedPointRemove),
                    onClick = {
                        chosen = null
                        set(points.filterIndexed { at, _ -> at != index })
                    },
                    height = 32.dp,
                )
            }
        }
    }
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(Spacing.sm)) {
        for (preset in SpeedPreset.entries) {
            ChoiceChip(stringResource(preset.label), selected = preset.matches(points), onClick = {
                chosen = null
                set(preset.points)
            })
        }
    }
    Box {
        Canvas(
            Modifier.fillMaxWidth().height(132.dp).clip(RoundedCornerShape(Radii.md)).background(ConcatColors.well)
                .pointerInput(clip.id) {
                    val inset = 12.dp.toPx()
                    val reach = 24.dp.toPx()
                    fun across(x: Float) = ((x - inset) / (size.width - 2 * inset)).toDouble().coerceIn(0.0, 1.0)
                    fun up(y: Float) = (1 - (y - inset) / (size.height - 2 * inset)).toDouble().coerceIn(0.0, 1.0)
                    awaitEachGesture {
                        val down = awaitFirstDown()
                        down.consume()
                        var now = shown
                        fun place(p: SpeedPoint) = Offset(
                            inset + (p.at * (size.width - 2 * inset)).toFloat(),
                            inset + ((1 - heightOf(p.speed)) * (size.height - 2 * inset)).toFloat(),
                        )
                        fun far(p: SpeedPoint) = place(p).let { hypot(it.x - down.position.x, it.y - down.position.y) }
                        var at = now.indices.minByOrNull { far(now[it]) }?.takeIf { far(now[it]) < reach }
                        var changed = false
                        if (at == null) {
                            val where = across(down.position.x).coerceIn(GAP, 1 - GAP)
                            // No room beside a point already there: that one is meant.
                            at = now.indices.firstOrNull { abs(now[it].at - where) < GAP }
                            if (at == null) {
                                at = now.count { it.at < where }
                                now = now.toMutableList().apply { add(at, SpeedPoint(where, speedAt(up(down.position.y)))) }
                                points = now
                                changed = true
                            }
                        }
                        val index = at
                        chosen = index
                        drag(down.id) { change ->
                            change.consume()
                            val old = now[index]
                            val ends = index == 0 || index == now.lastIndex
                            val low = if (ends) old.at else now[index - 1].at + GAP
                            val high = if (ends) old.at else now[index + 1].at - GAP
                            val to = if (low <= high) across(change.position.x).coerceIn(low, high) else old.at
                            // Near 1x is 1x, which a finger could not hit otherwise.
                            val speed = speedAt(up(change.position.y)).let { if (abs(ln(it) / ln(2.0)) < 0.08) 1.0 else it }
                            now = now.toMutableList().apply { set(index, SpeedPoint(to, speed)) }
                            points = now
                            changed = true
                        }
                        if (changed) apply(now)
                    }
                },
        ) {
            val inset = 12.dp.toPx()
            fun x(at: Double) = inset + (at * (size.width - 2 * inset)).toFloat()
            fun y(speed: Double) = inset + ((1 - heightOf(speed)) * (size.height - 2 * inset)).toFloat()
            for (speed in listOf(0.25, 0.5, 1.0, 2.0, 4.0)) {
                drawLine(
                    if (speed == 1.0) ConcatColors.lineStrong else ConcatColors.line,
                    Offset(inset, y(speed)), Offset(size.width - inset, y(speed)), strokeWidth = 1.dp.toPx(),
                )
            }
            val line = Path()
            points.firstOrNull()?.let { line.moveTo(x(it.at), y(it.speed)) }
            points.zipWithNext { a, b ->
                val wide = b.at - a.at
                for (part in 1..STEPS) {
                    val u = part.toDouble() / STEPS
                    // The engine's own cubic, through both points at their slopes.
                    val speed = a.speed * (2 * u * u * u - 3 * u * u + 1) + b.speed * (3 * u * u - 2 * u * u * u) +
                        wide * ((a.slope ?: 0.0) * (u * u * u - 2 * u * u + u) + (b.slope ?: 0.0) * (u * u * u - u * u))
                    line.lineTo(x(a.at + wide * u), y(speed.coerceAtLeast(0.01)))
                }
            }
            drawPath(line, ConcatColors.accent, style = Stroke(width = 2.dp.toPx()))
            points.forEachIndexed { index, point ->
                val centre = Offset(x(point.at), y(point.speed))
                drawCircle(ConcatColors.accent, (if (index == chosen) 9 else 6).dp.toPx(), centre)
                drawCircle(ConcatColors.page, 3.dp.toPx(), centre)
            }
        }
        // Until there is a point to move, how to make one.
        if (points.size <= 2 && chosen == null) {
            PanelLabel(stringResource(R.string.phoneEditor_speedCurveHint), Modifier.align(Alignment.BottomCenter).padding(horizontal = Spacing.md, vertical = Spacing.sm))
        }
    }
}

/** Straight pieces a stretch between two points is drawn in. */
private const val STEPS = 16
