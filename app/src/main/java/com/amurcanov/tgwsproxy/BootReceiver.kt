package com.amurcanov.tgwsproxy

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout

/** Only BOOT_COMPLETED, after credential-protected storage becomes available. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) return
        val pending = goAsync()
        val app = context.applicationContext
        CoroutineScope(SupervisorJob() + Dispatchers.IO).launch {
            var requested = false
            try {
                withTimeout(8_000L) {
                    val enabled = SettingsStore(app).autoStartOnBoot.first()
                    val busy = ProxyService.isRunning.value || ProxyService.startupInProgress.value
                    requested = BootHistory.begin(app, enabled, busy)
                    if (!requested) return@withTimeout
                    // Dispatch and success are separate. Only on native readiness can
                    // ProxyService record LISTENING. No call profile is opened here.
                    if (!ProxyController.startFromSavedSettings(app, fromBoot = true)) {
                        val invalidPort = parseProxyPort(SettingsStore(app).port.first()) == null
                        BootHistory.complete(
                            app,
                            if (invalidPort) BootOutcome.INVALID_PORT else BootOutcome.SETTINGS_FAILED,
                        )
                    }
                }
            } catch (failure: Exception) {
                // A coroutine timeout is also an IllegalStateException. Only
                // classify an explicit platform refusal as a system restriction.
                val denied = failure is SecurityException ||
                    (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                        failure is android.app.ForegroundServiceStartNotAllowedException)
                if (requested) {
                    BootHistory.complete(
                        app,
                        if (denied) BootOutcome.SYSTEM_DENIED else BootOutcome.SETTINGS_FAILED,
                    )
                } else {
                    BootHistory.settingsFailed(app)
                }
                Log.w("BootReceiver", "Automatic proxy start failed (${failure.javaClass.simpleName})")
            } finally {
                pending.finish()
            }
        }
    }
}
