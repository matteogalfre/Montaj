// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

package app.concat.editor

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.remember
import androidx.core.content.IntentCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import app.concat.editor.engine.Wakefulness
import app.concat.editor.media.aspectOf
import app.concat.editor.ui.EngineFailedScreen
import app.concat.editor.ui.editor.EditorScreen
import app.concat.editor.ui.projects.Aspect
import app.concat.editor.ui.projects.ProjectsScreen
import app.concat.editor.ui.projects.ShareChoice
import app.concat.editor.ui.projects.ShareDialog
import app.concat.editor.ui.projects.datedName
import app.concat.editor.ui.settings.SettingsScreen
import app.concat.editor.ui.settings.AppLanguage
import app.concat.editor.ui.theme.ConcatTheme
import android.util.Log
import android.widget.Toast
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Three screens: the projects, the editor on one of them, and settings. */
class MainActivity : ComponentActivity() {
    override fun attachBaseContext(newBase: Context) = super.attachBaseContext(AppLanguage.wrap(newBase))

    /** Files shared to the app, waiting to be told where they go. */
    private var shared by mutableStateOf(emptyList<Uri>())

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        sharedBy(intent).let { if (it.isNotEmpty()) shared = it }
    }

    /** What [intent] shares; nothing for one that only opens the app. */
    private fun sharedBy(intent: Intent): List<Uri> {
        // Opened from the recent apps, the share of last time comes again, its files no longer ours to read.
        if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return emptyList()
        return when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
            Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            else -> emptyList()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Light bar icons over the dark theme, whatever the phone's own setting.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        super.onCreate(savedInstanceState)
        // For a run driven over adb: --es open <project folder> [--es tool captions|speech]
        val opening = intent.getStringExtra("open")
        val openingTool = intent.getStringExtra("tool")
        val failure = concat.engineFailure
        if (failure != null) {
            setContent { ConcatTheme { EngineFailedScreen(failure) } }
            return
        }
        if (savedInstanceState == null) shared = sharedBy(intent)
        Smoke.run(concat)
        // The screen stays on while the engine runs a job (#695).
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                combine(Wakefulness.held, Wakefulness.copying) { job, copy -> job || copy }.collect { held ->
                    if (held) {
                        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    } else {
                        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    }
                }
            }
        }
        setContent {
            ConcatTheme {
                var open by rememberSaveable { mutableStateOf(opening) }
                var tool by rememberSaveable { mutableStateOf(openingTool) }
                // A new editor each time a project opens, even the same one again.
                var session by rememberSaveable { mutableIntStateOf(0) }
                var settings by rememberSaveable { mutableStateOf(false) }
                // Shared files on their way into the project opening, or into a montage.
                var incoming by remember { mutableStateOf(emptyList<Uri>()) }
                var montageOf by remember { mutableStateOf<List<Uri>?>(null) }
                var note by remember { mutableStateOf<String?>(null) }
                // What waits for the open project to be saved and closed.
                var next by remember { mutableStateOf<(() -> Unit)?>(null) }
                fun enter(project: String) {
                    session += 1
                    tool = null
                    settings = false
                    open = project
                }
                fun after(closing: () -> Unit) {
                    if (open == null) closing() else next = closing
                }
                if (shared.isNotEmpty()) {
                    ShareDialog(shared, open, onDismiss = { shared = emptyList() }) { choice ->
                        val files = shared
                        shared = emptyList()
                        when (choice) {
                            is ShareChoice.AddTo -> {
                                incoming = files
                                if (open != choice.path) enter(choice.path)
                            }
                            ShareChoice.NewProject -> after {
                                newProject(files) { project ->
                                    incoming = files
                                    enter(project)
                                }
                            }
                            ShareChoice.Montage -> after {
                                settings = false
                                montageOf = files
                            }
                        }
                    }
                }
                val path = open
                if (path == null && settings) {
                    SettingsScreen(onBack = { settings = false })
                } else if (path == null) {
                    ProjectsScreen(
                        onOpen = { project, startTool ->
                            session += 1
                            tool = startTool
                            open = project
                        },
                        onSettings = { settings = true },
                        montageOf = montageOf,
                        onTaken = { montageOf = null },
                        onMontage = { project, said ->
                            note = said
                            enter(project)
                        },
                    )
                } else {
                    EditorScreen(
                        path, session,
                        onClosed = {
                            open = null
                            tool = null
                            note = null
                            next?.let { then ->
                                next = null
                                then()
                            }
                        },
                        startTool = tool,
                        incoming = incoming,
                        onTaken = { incoming = emptyList() },
                        leave = next != null,
                        note = note,
                    )
                }
            }
        }
    }

    /** A project of its own for [files], in the shape of the first video among them. */
    private fun newProject(files: List<Uri>, onMade: (String) -> Unit) {
        lifecycleScope.launch {
            try {
                val shape = withContext(Dispatchers.IO) { aspectOf(files) } ?: Aspect.Portrait
                val name = getString(R.string.phoneProjects_defaultName, datedName())
                onMade(concat.api.createProject(concat.projectsDir.absolutePath, name, shape.width, shape.height, 30))
            } catch (error: Exception) {
                Log.w("concat-share", "no project for what was shared", error)
                Toast.makeText(this@MainActivity, error.message ?: getString(R.string.phoneJobs_didNotWork), Toast.LENGTH_LONG).show()
            }
        }
    }
}
