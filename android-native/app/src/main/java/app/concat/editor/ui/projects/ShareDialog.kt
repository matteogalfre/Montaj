// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor.ui.projects

import android.net.Uri
import android.util.Log
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import app.concat.editor.R
import app.concat.editor.api.ProjectInfo
import app.concat.editor.concat
import app.concat.editor.ui.components.GhostButton
import app.concat.editor.ui.components.PanelLabel
import app.concat.editor.ui.theme.ConcatColors
import app.concat.editor.ui.theme.ConcatType
import app.concat.editor.ui.theme.Spacing
import java.io.File

/** What to do with files shared to the app. */
sealed interface ShareChoice {
    data class AddTo(val path: String) : ShareChoice
    data object NewProject : ShareChoice
    data object Montage : ShareChoice
}

/** Asks where [files] go: the project [open], or the last one worked on, a new one, or a montage of them. */
@Composable
fun ShareDialog(files: List<Uri>, open: String?, onDismiss: () -> Unit, onChoose: (ShareChoice) -> Unit) {
    val app = LocalContext.current.concat
    var last by remember { mutableStateOf<ProjectInfo?>(null) }
    LaunchedEffect(open) {
        try {
            val all = app.api.listProjects().filter { File(it.path).isDirectory }
            last = all.firstOrNull { it.path == open } ?: all.firstOrNull().takeIf { open == null }
        } catch (error: Exception) {
            Log.w("concat-share", "no projects to add to", error)
        }
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = ConcatColors.launchRaised,
        title = { Text(stringResource(R.string.phoneShare_title), style = ConcatType.title) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(Spacing.md)) {
                PanelLabel(stringResource(R.string.phoneShare_files, files.size))
                last?.let { project ->
                    GhostButton(stringResource(R.string.phoneShare_addTo, project.name), { onChoose(ShareChoice.AddTo(project.path)) }, Modifier.fillMaxWidth())
                }
                GhostButton(stringResource(R.string.start_newProject), { onChoose(ShareChoice.NewProject) }, Modifier.fillMaxWidth())
                GhostButton(stringResource(R.string.phoneMontage_title), { onChoose(ShareChoice.Montage) }, Modifier.fillMaxWidth())
            }
        },
        confirmButton = {},
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.common_cancel)) } },
    )
}
