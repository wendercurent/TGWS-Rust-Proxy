package com.amurcanov.tgwsproxy

import android.content.Context
import android.content.SharedPreferences
import android.os.Build
import android.provider.Settings
import androidx.core.content.edit

internal enum class BootOutcome {
    DISABLED, ARMED, REQUESTED, LISTENING, ALREADY_RUNNING, USER_STOPPED,
    SYSTEM_DENIED, SETTINGS_FAILED, INVALID_PORT, PORT_IN_USE, START_FAILED
}

internal fun shouldStartAfterBoot(
    enabled: Boolean,
    currentBoot: Int,
    lastBoot: Int,
    runningOrStarting: Boolean,
): Boolean = enabled && !runningOrStarting && (currentBoot < 0 || currentBoot != lastBoot)

/**
 * Only the last boot number and outcome are retained in credential-protected storage.
 * Android 15 can redeliver BOOT_COMPLETED following a force stop and subsequent launch.
 * Do not replay an old start command or undo an explicit stop during the same boot.
 */
internal object BootHistory {
    private const val BOOT = "last_boot"
    private const val OUTCOME = "outcome"

    fun store(context: Context): SharedPreferences =
        context.applicationContext.getSharedPreferences("proxy_boot", Context.MODE_PRIVATE)

    private fun current(context: Context): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) runCatching {
            Settings.Global.getInt(context.contentResolver, Settings.Global.BOOT_COUNT, -1)
        }.getOrDefault(-1) else -1

    @Synchronized
    fun arm(context: Context, enabled: Boolean) {
        save(context, current(context), if (enabled) BootOutcome.ARMED else BootOutcome.DISABLED)
    }

    @Synchronized
    fun begin(context: Context, enabled: Boolean, busy: Boolean): Boolean {
        val boot = current(context)
        val last = store(context).getInt(BOOT, -1)
        if (!shouldStartAfterBoot(enabled, boot, last, busy)) {
            if (!enabled) save(context, boot, BootOutcome.DISABLED)
            else if (busy && boot != last) save(context, boot, BootOutcome.ALREADY_RUNNING)
            return false
        }
        save(context, boot, BootOutcome.REQUESTED)
        return true
    }

    @Synchronized
    fun settingsFailed(context: Context) {
        val boot = current(context)
        if (boot < 0 || store(context).getInt(BOOT, -1) != boot) {
            save(context, boot, BootOutcome.SETTINGS_FAILED)
        }
    }

    @Synchronized
    fun complete(context: Context, outcome: BootOutcome) {
        if (status(context) == BootOutcome.REQUESTED) save(context, current(context), outcome)
    }

    @Synchronized
    fun stopped(context: Context) {
        save(context, current(context), BootOutcome.USER_STOPPED)
    }

    @Synchronized
    fun status(context: Context): BootOutcome? {
        val prefs = store(context)
        val boot = current(context)
        if (boot >= 0 && prefs.getInt(BOOT, boot) != boot) return null
        val result = prefs.getString(OUTCOME, null)
        return BootOutcome.entries.firstOrNull { it.name == result } ?: BootOutcome.ARMED
    }

    private fun save(context: Context, boot: Int, result: BootOutcome) {
        store(context).edit {
            putInt(BOOT, boot)
            putString(OUTCOME, result.name)
        }
    }
}
