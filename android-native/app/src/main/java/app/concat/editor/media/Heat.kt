// SPDX-License-Identifier: AGPL-3.0-or-later

package app.concat.editor.media

import android.content.Context
import android.os.Build
import android.os.PowerManager
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOf

/** How hot the phone says it is, as `PowerManager.THERMAL_STATUS_*`; always none before Android 10. */
fun heat(context: Context): Flow<Int> {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return flowOf(0)
    val power = context.getSystemService(PowerManager::class.java) ?: return flowOf(0)
    return callbackFlow {
        // Called with the status there is as soon as it is added.
        val listener = PowerManager.OnThermalStatusChangedListener { trySend(it) }
        power.addThermalStatusListener(listener)
        awaitClose { power.removeThermalStatusListener(listener) }
    }.distinctUntilChanged()
}
