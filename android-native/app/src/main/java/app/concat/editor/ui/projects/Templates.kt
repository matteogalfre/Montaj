// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.ui.projects

import android.app.Application
import android.graphics.BitmapFactory
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.viewmodel.compose.viewModel
import app.concat.editor.R
import app.concat.editor.api.TemplateCard
import app.concat.editor.concat
import app.concat.editor.media.bringIn
import app.concat.editor.media.rememberGallery
import app.concat.editor.montage.Look
import app.concat.editor.montage.LookGroup
import app.concat.editor.ui.theme.ConcatColors
import app.concat.editor.ui.theme.ConcatType
import app.concat.editor.ui.theme.Spacing
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

data class TemplatesUi(
    val loading: Boolean = true,
    val templates: List<TemplateCard> = emptyList(),
    /** The template a project is being made from. */
    val making: String? = null,
    val message: String? = null,
)

/**
 * The template library: the same templates the window's Templates tab
 * shows. Using one asks for a file per slot, in the slots' order, and makes
 * a new project from the template with them.
 */
class TemplatesViewModel(application: Application) : AndroidViewModel(application) {
    private val app = application.concat
    private val _ui = MutableStateFlow(TemplatesUi())
    val ui: StateFlow<TemplatesUi> = _ui

    fun load() {
        viewModelScope.launch {
            val templates = runCatching { app.api.templates() }
            _ui.update {
                it.copy(loading = false, templates = templates.getOrDefault(emptyList()), message = templates.exceptionOrNull()?.message)
            }
        }
    }

    fun dismissMessage() = _ui.update { it.copy(message = null) }

    /** [template] made into a new project with [picked] in its slots, in order; [onOpen] gets the project. */
    fun use(template: TemplateCard, picked: List<Uri>, onOpen: (String) -> Unit) {
        if (picked.isEmpty()) return
        val context = getApplication<Application>()
        if (picked.size != template.slots.size) {
            _ui.update { it.copy(message = context.getString(R.string.phoneTemplates_needsFiles, template.slots.size, picked.size)) }
            return
        }
        _ui.update { it.copy(making = template.path) }
        viewModelScope.launch {
            try {
                val files = withContext(Dispatchers.IO) { picked.map { app.bringIn(it) } }
                val path = app.api.useTemplate(
                    template.path, app.projectsDir.absolutePath, template.name,
                    template.slots.zip(files).map { (slot, file) -> slot.mediaId to file.absolutePath },
                )
                app.api.close(path, save = true)
                _ui.update { it.copy(making = null) }
                onOpen(path)
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                _ui.update { it.copy(making = null, message = error.message) }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TemplatesSheet(looks: List<Look>, onLook: (Look) -> Unit, onDismiss: () -> Unit, onOpen: (String) -> Unit, model: TemplatesViewModel = viewModel()) {
    val ui by model.ui.collectAsStateWithLifecycle()
    LaunchedEffect(Unit) { model.load() }
    var using by remember { mutableStateOf<TemplateCard?>(null) }
    val gallery = rememberGallery()
    // Pictures for a template of pictures only, any file for one with a sound slot.
    val pickVisual = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(20)) { uris ->
        using?.let { model.use(it, uris, onOpen) }
    }
    val pickOneVisual = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        using?.let { model.use(it, listOfNotNull(uri), onOpen) }
    }
    val pickFiles = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        using?.let { model.use(it, uris, onOpen) }
    }

    ModalBottomSheet(onDismissRequest = onDismiss, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true), containerColor = ConcatColors.launchPanel) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding().padding(horizontal = Spacing.lg)) {
            Text(stringResource(R.string.mediaPane_templates), style = ConcatType.title, color = ConcatColors.fg)
            if (ui.making != null) LinearProgressIndicator(Modifier.fillMaxWidth().padding(vertical = Spacing.sm), color = ConcatColors.accent)
            ui.message?.let {
                Text(it, style = ConcatType.body, color = ConcatColors.fgMuted, modifier = Modifier.padding(vertical = Spacing.sm).clickable { model.dismissMessage() })
            }
            LazyVerticalGrid(
                columns = GridCells.Adaptive(104.dp),
                modifier = Modifier.fillMaxWidth().padding(vertical = Spacing.md),
                horizontalArrangement = Arrangement.spacedBy(Spacing.md),
                verticalArrangement = Arrangement.spacedBy(Spacing.md),
            ) {
                for (group in LookGroup.entries) {
                    item(span = { GridItemSpan(maxLineSpan) }) { Shelf(stringResource(group.title)) }
                    items(looks.filter { it.group == group }, key = { it.id }) { look -> LookTile(look, Modifier.fillMaxWidth(), enabled = ui.making == null) { onLook(look) } }
                }
                item(span = { GridItemSpan(maxLineSpan) }) { Shelf(stringResource(R.string.phoneLooks_groupYours)) }
                if (ui.templates.isEmpty()) {
                    item(span = { GridItemSpan(maxLineSpan) }) {
                        Text(
                            stringResource(if (ui.loading) R.string.phoneCommon_loading else R.string.phoneTemplates_none),
                            style = ConcatType.label,
                            color = ConcatColors.fgMuted,
                            modifier = Modifier.padding(bottom = Spacing.xl),
                        )
                    }
                }
                items(ui.templates, key = { it.path }) { template ->
                    TemplateTile(template, enabled = ui.making == null) {
                        using = template
                        val visual = template.slots.all { it.kind == "video" || it.kind == "image" }
                        when {
                            template.slots.isEmpty() -> model.use(template, emptyList(), onOpen)
                            visual && template.slots.size == 1 ->
                                gallery { pickOneVisual.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo)) }
                            visual -> gallery { pickVisual.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo)) }
                            else -> pickFiles.launch(arrayOf("video/*", "image/*", "audio/*"))
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Shelf(name: String) = Text(name, style = ConcatType.heading, color = ConcatColors.fg, modifier = Modifier.padding(top = Spacing.sm))

/** A ready-made template by its poster, drawn by the engine with the template itself. */
@Composable
fun LookTile(look: Look, modifier: Modifier, enabled: Boolean = true, onUse: () -> Unit) {
    val context = LocalContext.current
    val poster by produceState<ImageBitmap?>(null, look.id) {
        value = withContext(Dispatchers.IO) { runCatching { context.assets.open(look.poster).use { BitmapFactory.decodeStream(it) }?.asImageBitmap() }.getOrNull() }
    }
    val name = stringResource(look.name)
    Column(modifier.clip(RoundedCornerShape(12.dp)).clickable(enabled = enabled, onClickLabel = name, onClick = onUse)) {
        Box(Modifier.fillMaxWidth().aspectRatio(9f / 14f).clip(RoundedCornerShape(12.dp)).background(ConcatColors.launchRaised)) {
            poster?.let { Image(it, contentDescription = null, modifier = Modifier.matchParentSize(), contentScale = ContentScale.Crop) }
        }
        Text(name, style = ConcatType.label, color = ConcatColors.fg, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(top = 6.dp, bottom = 2.dp))
    }
}

@Composable
private fun TemplateTile(template: TemplateCard, enabled: Boolean, onUse: () -> Unit) {
    val poster = remember(template.poster) { template.poster?.let { BitmapFactory.decodeFile(it)?.asImageBitmap() } }
    Column(Modifier.clip(RoundedCornerShape(12.dp)).clickable(enabled = enabled, onClick = onUse)) {
        val ratio = if (template.width > 0 && template.height > 0) template.width.toFloat() / template.height else 9f / 16f
        val frame = Modifier.fillMaxWidth().aspectRatio(ratio.coerceIn(0.5f, 1.8f)).clip(RoundedCornerShape(12.dp))
            .border(1.dp, ConcatColors.line, RoundedCornerShape(12.dp))
        if (poster != null) {
            Image(poster, contentDescription = null, modifier = frame, contentScale = ContentScale.Crop)
        } else {
            Box(frame.background(ConcatColors.launchRaised), contentAlignment = Alignment.Center) {}
        }
        Text(template.name, style = ConcatType.label, color = ConcatColors.fg, maxLines = 1, modifier = Modifier.padding(top = 6.dp))
        Text(
            if (template.slots.size == 1) stringResource(R.string.phoneTemplates_oneSlot)
            else stringResource(R.string.phoneTemplates_slots, template.slots.size),
            style = ConcatType.caption,
            color = ConcatColors.fgDim,
        )
    }
}
