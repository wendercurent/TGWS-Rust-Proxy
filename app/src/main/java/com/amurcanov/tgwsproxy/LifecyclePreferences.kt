package com.amurcanov.tgwsproxy

import android.app.Application
import android.content.Context
import android.widget.Toast
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Changes initiated by a tap must survive disposal of the settings page. */
internal object LifecyclePreferences {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val writes = Mutex()
    private var modeSaved = true

    private class Draft(val app: Application, val persist: suspend (SettingsStore) -> Unit)
    private var pending: Draft? = null
    private var timer: Job? = null
    private var draftSaved = true

    // A snapshot belongs to the application, not the page. A new edit replaces
    // only a queued draft, never a write that has already started.
    @androidx.annotation.MainThread
    fun scheduleSettings(context: Context, block: suspend (SettingsStore) -> Unit) {
        val draft = Draft(context.applicationContext as Application, block)
        pending = draft
        timer?.cancel()
        timer = scope.launch {
            delay(300)
            writes.withLock {
                if (pending === draft) flushDraft()
            }
        }
    }

    private suspend fun flushDraft() {
        val draft = pending ?: return
        pending = null
        timer = null
        draftSaved = false
        try {
            draft.persist(SettingsStore(draft.app))
            draftSaved = true
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            Toast.makeText(draft.app, R.string.preference_write_failed, Toast.LENGTH_LONG).show()
        }
    }

    // Work runs in our application scope so a cancelled start cannot cancel a save.
    suspend fun awaitPending(): Boolean = scope.async {
        writes.withLock {
            while (pending != null) {
                timer?.cancel()
                flushDraft()
            }
            modeSaved && draftSaved
        }
    }.await()

    private fun save(context: Context, action: suspend (SettingsStore, Context) -> Unit): Job {
        val app = context.applicationContext
        return scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                writes.withLock { action(SettingsStore(app), app) }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                Toast.makeText(app, R.string.preference_write_failed, Toast.LENGTH_LONG).show()
            }
        }
    }

    fun setAutoStartOnBoot(context: Context, enabled: Boolean) = save(context) { settings, app ->
        settings.saveAutoStartOnBoot(enabled)
        BootHistory.arm(app, enabled)
    }

    fun rotateSecret(context: Context) = save(context) { settings, _ ->
        if (!ProxyService.isRunning.value && !ProxyService.startupInProgress.value) {
            settings.secrets.rotate()
        }
    }

    fun setDeveloperMode(context: Context, enabled: Boolean) = save(context) { settings, _ ->
        settings.saveDeveloperMode(enabled)
    }

    fun setRouteMode(context: Context, mode: RouteMode) {
        // Compose may still display an enabled card for a frame after startup.
        if (ProxyService.isRunning.value || ProxyService.startupInProgress.value) {
            Toast.makeText(context, R.string.route_stop_to_change, Toast.LENGTH_SHORT).show()
            return
        }
        save(context) { settings, _ ->
            modeSaved = false
            settings.saveRouteMode(mode)
            modeSaved = true
        }
    }
}
