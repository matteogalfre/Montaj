// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.ui.projects

import android.app.Application
import android.net.Uri
import android.util.Log
import androidx.annotation.StringRes
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import app.concat.editor.R
import app.concat.editor.api.Marks
import app.concat.editor.concat
import app.concat.editor.media.aspectOf
import app.concat.editor.media.isSound
import app.concat.editor.media.nameOf
import app.concat.editor.media.rememberGallery
import app.concat.editor.montage.Look
import app.concat.editor.montage.Montage
import app.concat.editor.montage.MontageChoice
import app.concat.editor.montage.MontageStep
import app.concat.editor.montage.TALK_MODELS
import app.concat.editor.montage.makeMontage
import app.concat.editor.ui.components.ChoiceChip
import app.concat.editor.ui.components.GhostButton
import app.concat.editor.ui.components.PanelLabel
import app.concat.editor.ui.editor.ModelPicker
import app.concat.editor.ui.theme.ConcatColors
import app.concat.editor.ui.theme.ConcatType
import app.concat.editor.ui.theme.Radii
import app.concat.editor.ui.theme.Spacing
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

data class MontageUi(val step: MontageStep? = null, val made: Montage? = null, val failure: String? = null)

/** The montage being made, which outlives a turn of the screen. */
class MontageViewModel(application: Application) : AndroidViewModel(application) {
    private val app = application.concat
    private val _ui = MutableStateFlow(MontageUi())
    val ui: StateFlow<MontageUi> = _ui
    private var making: Job? = null

    fun make(choice: MontageChoice) {
        if (making?.isActive == true) return
        _ui.value = MontageUi(step = MontageStep.Adding(1, choice.pictures.size + 1))
        making = viewModelScope.launch {
            try {
                val made = makeMontage(app, choice) { step -> _ui.update { it.copy(step = step) } }
                _ui.value = MontageUi(made = made)
            } catch (error: CancellationException) {
                _ui.value = MontageUi()
                throw error
            } catch (error: Exception) {
                Log.w("concat-montage", "no montage", error)
                _ui.value = MontageUi(failure = error.message ?: getApplication<Application>().getString(R.string.phoneJobs_didNotWork))
            }
        }
    }

    fun stop() {
        making?.cancel()
        _ui.value = MontageUi()
    }

    fun taken() {
        _ui.value = MontageUi()
    }
}

/** How long a montage may be asked to run; the whole song for none. */
private val LENGTHS = listOf(15.0, 30.0, 60.0, null)

/** The paces offered, the beat's own words shortened to how it feels. */
private val PACES = listOf(Marks.Auto to R.string.phoneMontage_paceAuto, Marks.Every to R.string.phoneMontage_paceFast, Marks.Bar to R.string.phoneMontage_paceCalm)

/**
 * Videos, a song and a few choices, made into a project cut to the beat.
 * [given] are the files shared to the app, if that is where it began.
 */
@Composable
fun MontageDialog(
    given: List<Uri>,
    name: String,
    onDismiss: () -> Unit,
    onMade: (Montage) -> Unit,
    /** The ready-made template it is made with; the song is then a choice, and a title is offered. */
    look: Look? = null,
    model: MontageViewModel = viewModel(),
) {
    val ui by model.ui.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val talks = look?.talks == true
    var pictures by remember { mutableStateOf(emptyList<Uri>()) }
    var song by remember { mutableStateOf<Uri?>(null) }
    var songName by remember { mutableStateOf("") }
    var aspect by remember { mutableStateOf(Aspect.Portrait) }
    var seconds by remember { mutableStateOf<Double?>(30.0) }
    var marks by remember { mutableStateOf(Marks.Auto) }
    var keepSound by remember { mutableStateOf(false) }
    var words by remember { mutableStateOf("") }
    LaunchedEffect(given) {
        val (sounds, seen) = withContext(Dispatchers.IO) { given.partition { context.isSound(it) } }
        if (seen.isNotEmpty()) pictures = seen
        sounds.firstOrNull()?.let { song = it }
    }
    // Somebody talking is watched on a phone held upright, however it was filmed.
    if (!talks) LaunchedEffect(pictures) { withContext(Dispatchers.IO) { context.aspectOf(pictures) }?.let { aspect = it } }
    val store = context.concat.models
    val models by store.state.collectAsStateWithLifecycle()
    if (talks) LaunchedEffect(Unit) { store.refresh() }
    val ears = models.info.transcribers.filter { !it.englishOnly }
    val here = ears.filter { it.downloaded }
    var picked by remember { mutableStateOf<String?>(null) }
    // The best that is here: the one that times words, or else the largest.
    val ear = here.firstOrNull { it.id == picked } ?: here.firstOrNull { it.id == TALK_MODELS.first() } ?: here.maxByOrNull { it.sizeBytes }
    LaunchedEffect(song) { songName = song?.let { uri -> withContext(Dispatchers.IO) { context.nameOf(uri) } }.orEmpty() }
    LaunchedEffect(ui.made) {
        ui.made?.let {
            model.taken()
            onMade(it)
        }
    }
    val gallery = rememberGallery()
    val sounds = rememberGallery(sounds = true)
    val pickPictures = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(50)) { if (it.isNotEmpty()) pictures = it }
    val pickSong = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { if (it != null) song = it }
    val running = ui.step
    val screen = LocalView.current
    if (running != null) {
        // Copying large videos takes a while; a screen gone dark would stop it.
        DisposableEffect(screen) {
            screen.keepScreenOn = true
            onDispose { screen.keepScreenOn = false }
        }
    }
    AlertDialog(
        // Being made, only Cancel puts it away: a tap beside it would throw the work out.
        onDismissRequest = { if (running == null) onDismiss() },
        containerColor = ConcatColors.launchRaised,
        title = { Text(stringResource(look?.name ?: R.string.phoneMontage_title), style = ConcatType.title) },
        text = {
            if (running != null) {
                Column(verticalArrangement = Arrangement.spacedBy(Spacing.md)) {
                    Text(
                        when (running) {
                            is MontageStep.Adding -> stringResource(R.string.phoneEditor_importing, running.at, running.of)
                            is MontageStep.Listening -> stringResource(R.string.beats_listening)
                            is MontageStep.Hearing -> stringResource(R.string.phoneVlog_hearing)
                            MontageStep.Arranging -> stringResource(if (talks) R.string.phoneVlog_arranging else R.string.phoneMontage_arranging)
                        },
                        style = ConcatType.body,
                    )
                    LinearProgressIndicator(
                        progress = {
                            when (running) {
                                is MontageStep.Adding -> (running.at - 1f) / running.of * if (talks) 0.3f else 0.7f
                                is MontageStep.Hearing -> 0.3f + 0.65f * running.fraction
                                is MontageStep.Listening -> 0.7f + 0.25f * running.fraction
                                MontageStep.Arranging -> 0.95f
                            }
                        },
                        modifier = Modifier.fillMaxWidth(),
                        color = ConcatColors.accent,
                        trackColor = ConcatColors.fieldActive,
                    )
                }
            } else {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(Spacing.md)) {
                    PanelLabel(stringResource(if (talks) R.string.phoneVlog_note else if (look == null) R.string.phoneMontage_note else R.string.phoneLooks_note))
                    Pick(
                        stringResource(R.string.phoneMontage_videos),
                        if (pictures.isEmpty()) "" else stringResource(R.string.phoneMontage_chosen, pictures.size),
                    ) { gallery { pickPictures.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo)) } }
                    if (look != null) TitleField(words, if (talks) R.string.phoneVlog_hook else R.string.phoneLooks_title) { words = it }
                    Pick(stringResource(if (look == null) R.string.phoneMontage_song else R.string.phoneLooks_song), songName) { sounds { pickSong.launch(arrayOf("audio/*")) } }
                    Choices(stringResource(R.string.phoneEditor_aspect), Aspect.entries, aspect, { it.label }) { aspect = it }
                    if (song != null && !talks) Choices(
                        stringResource(R.string.phoneMontage_length), LENGTHS, seconds,
                        { if (it == null) stringResource(R.string.phoneMontage_wholeSong) else if (it < 60) "${it.toInt()} s" else "${(it / 60).toInt()} min" },
                    ) { seconds = it }
                    if (look == null) Choices(stringResource(R.string.phoneMontage_pace), PACES, PACES.first { it.first == marks }, { stringResource(it.second) }) { marks = it.first }
                    if (talks) {
                        PanelLabel(stringResource(R.string.captions_captions))
                        if (here.isEmpty()) PanelLabel(stringResource(R.string.phoneVlog_noModel))
                        val shown = ears.filter { it.downloaded || it.id in TALK_MODELS }.sortedByDescending { it.id == TALK_MODELS.first() }
                        ModelPicker(shown, ear?.id, models.downloads, { picked = it.id }, store::download)
                        models.error?.let { Text(it, style = ConcatType.label, color = ConcatColors.danger) }
                    } else {
                        ChoiceChip(stringResource(R.string.phoneMontage_keepSound), selected = keepSound, onClick = { keepSound = !keepSound })
                    }
                    ui.failure?.let { Text(it, style = ConcatType.label, color = ConcatColors.danger) }
                }
            }
        },
        confirmButton = {
            if (running == null) {
                val music = song
                TextButton(
                    enabled = pictures.isNotEmpty() && (music != null || look != null),
                    onClick = { model.make(MontageChoice(name, pictures, music, aspect, seconds, look?.marks ?: marks, keepSound || talks, look, words, ear?.id?.takeIf { talks })) },
                ) { Text(stringResource(R.string.start_create)) }
            }
        },
        dismissButton = {
            TextButton(onClick = {
                model.stop()
                if (running == null) onDismiss()
            }) { Text(stringResource(R.string.common_cancel)) }
        },
    )
}

/** The words the template opens on; none at all is fine. */
@Composable
private fun TitleField(words: String, @StringRes hint: Int, onChange: (String) -> Unit) {
    BasicTextField(
        value = words,
        onValueChange = { onChange(it.take(40)) },
        singleLine = true,
        textStyle = ConcatType.body.copy(color = ConcatColors.fg),
        cursorBrush = SolidColor(ConcatColors.accent),
        modifier = Modifier.fillMaxWidth(),
        decorationBox = { field ->
            Box(
                Modifier.fillMaxWidth().height(44.dp).clip(RoundedCornerShape(Radii.md)).background(ConcatColors.launchField).padding(horizontal = Spacing.md),
                contentAlignment = Alignment.CenterStart,
            ) {
                if (words.isEmpty()) Text(stringResource(hint), style = ConcatType.body, color = ConcatColors.fgMuted)
                field()
            }
        },
    )
}

@Composable
private fun Pick(label: String, chosen: String, onPick: () -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.md)) {
        Column(Modifier.weight(1f)) {
            Text(label, style = ConcatType.label, color = ConcatColors.fg)
            if (chosen.isNotEmpty()) Text(chosen, style = ConcatType.caption, color = ConcatColors.accent, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        GhostButton(stringResource(R.string.start_choose), onPick, height = 36.dp)
    }
}

@Composable
private fun <T> Choices(label: String, options: List<T>, chosen: T, name: @Composable (T) -> String, onChoose: (T) -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
        PanelLabel(label)
        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(Spacing.sm)) {
            for (option in options) ChoiceChip(name(option), selected = option == chosen, onClick = { onChoose(option) })
        }
    }
}
