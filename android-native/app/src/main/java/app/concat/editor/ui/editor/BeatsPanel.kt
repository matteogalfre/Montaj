// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.ui.editor

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import app.concat.editor.R
import app.concat.editor.api.Beats
import app.concat.editor.api.Clip
import app.concat.editor.api.Marks
import app.concat.editor.ui.components.AccentButton
import app.concat.editor.ui.components.ChoiceChip
import app.concat.editor.ui.components.GhostButton
import app.concat.editor.ui.components.PanelLabel
import app.concat.editor.ui.components.ToolPanel
import app.concat.editor.ui.theme.ConcatColors
import app.concat.editor.ui.theme.ConcatType
import app.concat.editor.ui.theme.Spacing

/** A song's beats, found as the panel opens, and the two edits that follow them. */
@Composable
fun BeatsPanel(
    clip: Clip,
    beats: Beats?,
    onFind: (String) -> Unit,
    onCut: (Marks) -> Unit,
    onArrange: (Marks) -> Unit,
    onClose: () -> Unit,
) {
    var marks by remember { mutableStateOf(Marks.Auto) }
    LaunchedEffect(clip.mediaId) { onFind(clip.mediaId) }
    val found = beats?.of(clip).orEmpty()
    ToolPanel(stringResource(R.string.beats_title), onClose = onClose, onConfirm = onClose) {
        Text(
            when {
                beats == null -> stringResource(R.string.beats_listening)
                found.isEmpty() -> stringResource(R.string.beats_none)
                else -> beats.tempo?.let { stringResource(R.string.beats_bpm, "%.0f".format(it)) } ?: ""
            },
            style = ConcatType.label,
            color = if (found.isEmpty()) ConcatColors.fgMuted else ConcatColors.accent,
        )
        Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(Spacing.sm)) {
            for (option in Marks.entries) {
                ChoiceChip(stringResource(option.label), selected = marks == option, onClick = { marks = option })
            }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(Spacing.sm)) {
            GhostButton(stringResource(R.string.phoneEditor_beatsCut), { onCut(marks) }, Modifier.weight(1f), enabled = found.isNotEmpty())
            AccentButton(stringResource(R.string.phoneEditor_beatsArrange), { onArrange(marks) }, Modifier.weight(1f), enabled = found.isNotEmpty())
        }
        PanelLabel(stringResource(R.string.beats_arrangeNote))
    }
}

val Marks.label: Int
    get() = when (this) {
        Marks.Auto -> R.string.phoneMontage_paceAuto
        Marks.Every -> R.string.beats_marksEvery
        Marks.Second -> R.string.beats_marksSecond
        Marks.Bar -> R.string.beats_marksBar
    }
