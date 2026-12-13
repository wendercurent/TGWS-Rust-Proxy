package com.amurcanov.tgwsproxy.ui

import android.app.ActivityManager
import android.content.Context
import android.content.SharedPreferences
import android.os.Build
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.amurcanov.tgwsproxy.BootHistory
import com.amurcanov.tgwsproxy.BootOutcome
import com.amurcanov.tgwsproxy.R

@Composable
internal fun BootStartStatus() {
    val context = LocalContext.current.applicationContext
    var status by remember(context) { mutableStateOf(BootHistory.status(context)) }
    var restricted by remember { mutableStateOf(false) }
    LifecycleResumeEffect(context) {
        val prefs = BootHistory.store(context)
        val listener = SharedPreferences.OnSharedPreferenceChangeListener { _, _ ->
            status = BootHistory.status(context)
        }
        prefs.registerOnSharedPreferenceChangeListener(listener)
        status = BootHistory.status(context)
        restricted = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
            (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager).isBackgroundRestricted
        onPauseOrDispose { prefs.unregisterOnSharedPreferenceChangeListener(listener) }
    }

    val notice = when (status) {
        BootOutcome.DISABLED, BootOutcome.ARMED -> null
        BootOutcome.USER_STOPPED -> R.string.boot_user_stopped
        BootOutcome.ALREADY_RUNNING -> R.string.boot_already_active
        BootOutcome.LISTENING -> R.string.boot_listener_started
        BootOutcome.REQUESTED -> R.string.boot_unconfirmed
        BootOutcome.SYSTEM_DENIED -> R.string.foreground_start_denied
        BootOutcome.SETTINGS_FAILED -> R.string.boot_settings_failed
        BootOutcome.INVALID_PORT -> R.string.boot_invalid_port
        BootOutcome.PORT_IN_USE -> R.string.boot_busy
        BootOutcome.START_FAILED -> R.string.boot_start_failed
        null -> if (restricted) null else R.string.boot_not_received
    }
    if (notice != null) {
        Text(
            text = stringResource(notice),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    if (restricted) {
        Text(
            text = stringResource(R.string.boot_restricted),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.error,
        )
    }
}
