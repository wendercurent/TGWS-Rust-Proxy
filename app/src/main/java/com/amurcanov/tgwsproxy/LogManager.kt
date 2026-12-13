package com.amurcanov.tgwsproxy

import android.content.Context
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.retryWhen
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

internal enum class ServiceEvent(val stage: String, val failed: Boolean = false) {
    START("proxy_start"),
    BOOT_START("proxy_boot_start"),
    LISTENING("proxy_listening"),
    START_FAILED("proxy_start_failed", true),
    FOREGROUND_FAILED("foreground_failed", true),
    STOPPED("proxy_stopped"),
}

internal enum class LogStatus { LOADING, READY, FAILED }
internal data class LogSnapshot(
    val status: LogStatus = LogStatus.LOADING,
    val entries: List<LogEntry> = emptyList(),
)

/** One process-wide owner. A service can start without an Activity and vice versa. */
internal object LogManager {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var observer: Job? = null
    private val journal = EventJournal(NativeProxy::captureEvents, NativeProxy::drainEvents)
    val state: StateFlow<LogSnapshot> get() = journal.state

    @Synchronized
    fun attach(context: Context) {
        if (observer?.isActive == true) return
        val preferences = SettingsStore(context.applicationContext)
        observer = scope.launch { journal.observe(preferences.developerMode) }
    }

    fun record(event: ServiceEvent) = journal.record(event)
    fun clearLogs() = journal.clear()
    fun retry() = journal.retry()
}

internal class EventJournal(
    private val capture: (Boolean) -> Unit,
    private val drain: () -> String,
) {
    private data class Command(val retry: Int = 0, val clear: Int = 0)
    private val command = MutableStateFlow(Command())
    private val snapshot = MutableStateFlow(LogSnapshot())
    val state: StateFlow<LogSnapshot> = snapshot
    private val entries = ArrayDeque<LogEntry>()
    private var nextKey = 0L
    private var cleared = 0
    @Volatile private var enabled = false

    fun retry() = command.update { it.copy(retry = it.retry + 1) }
    fun clear() = command.update { it.copy(clear = it.clear + 1) }

    /** No reader in the background. The native ring holds the newest events until return. */
    suspend fun observe(setting: Flow<Boolean>) {
        val visible = snapshot.subscriptionCount.map { it > 0 }.distinctUntilChanged()
        // Upstream preference read errors occur outside collectLatest. Stop
        // capturing until a successful reread and wait for an explicit retry.
        val preference = setting.map<Boolean, Boolean?> { it }.retryWhen { failure, _ ->
            if (failure !is Exception || failure is CancellationException) return@retryWhen false
            val attempt = command.value.retry
            emit(null)
            command.first { it.retry != attempt }
            true
        }
        try {
            combine(preference.distinctUntilChanged(), visible, command) { mode, active, action -> Triple(mode, active, action) }
                .collectLatest { (requested, subscribed, action) ->
                    try {
                        if (requested != true) {
                            disable(if (requested == null) LogStatus.FAILED else LogStatus.LOADING)
                            return@collectLatest
                        }
                        if (!enabled) {
                            capture(true)
                            enabled = true
                        }
                        if (action.clear != cleared) {
                            drain()
                            cleared = action.clear
                            reset(LogStatus.READY)
                        }
                        if (!subscribed) return@collectLatest
                        if (snapshot.value.status == LogStatus.FAILED) {
                            snapshot.value = LogSnapshot()
                        }
                        while (true) {
                            readBatch()
                            delay(300)
                        }
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (_: LinkageError) {
                        snapshot.value = LogSnapshot(LogStatus.FAILED)
                    } catch (_: Exception) {
                        snapshot.value = LogSnapshot(LogStatus.FAILED)
                    }
                }
        } finally {
            disable()
        }
    }

    private fun disable(status: LogStatus = LogStatus.LOADING) {
        val wasEnabled = enabled
        enabled = false
        reset(status)
        if (wasEnabled) capture(false)
    }

    @Synchronized
    private fun reset(status: LogStatus) {
        entries.clear()
        snapshot.value = LogSnapshot(status)
    }

    @Synchronized
    fun record(event: ServiceEvent) {
        if (enabled) add("stage=" + event.stage, if (event.failed) 6 else 4)
    }

    // Only the native allowlist and the fixed ServiceEvent enum feed this screen.
    // No OS logcat subprocess, free-form exceptions, URLs or server names.
    private fun readBatch() {
        val rows = drain().lineSequence().filter { it.startsWith("stage=") }.take(96).map { raw ->
            val stage = raw.substringAfter("stage=").substringBefore(' ')
            val priority = when {
                stage.endsWith("_failed") || stage == "routes_exhausted" ||
                    stage == "transport_error" || stage == "transport_envelope_invalid" -> 6
                stage == "quality_degraded" || stage == "cf_http_rate_limit" ||
                    "outcome=timeout" in raw || "outcome=certificate_rejected" in raw -> 5
                else -> 4
            }
            formatRoute(raw.take(240)) to priority
        }.toList()
        synchronized(this) {
            for ((message, priority) in rows) add(message, priority)
            if (snapshot.value.status != LogStatus.READY || entries.lastOrNull() != snapshot.value.entries.lastOrNull()) {
                snapshot.value = LogSnapshot(LogStatus.READY, entries.toList())
            }
        }
    }

    private fun add(message: String, priority: Int) {
        val previous = entries.lastOrNull()
        if (previous != null && previous.message == message && previous.priority == priority) {
            entries.removeLast()
            entries.addLast(previous.copy(count = previous.count + 1))
            return
        }
        if (entries.size == 120) entries.removeFirst()
        entries.addLast(LogEntry("event_" + nextKey++, message, 1, priority == 6, priority))
    }

    private fun formatRoute(line: String): String {
        if (!line.startsWith("stage=route_pinned ")) return line
        val family = line.substringAfter("kind=", "").substringBefore(' ')
        val label = when (family) {
            "CfH2Media" -> "CF HTTP/2 · TLS/443"
            "Tcp" -> "MTProto TCP"
            "DirectWss", "CfWss", "WorkerWss" -> {
                val name = if (family == "CfWss") "CF" else family.removeSuffix("Wss")
                when {
                    "secure=true" in line -> "$name WSS/443"
                    "secure=false" in line -> "$name WS/80"
                    else -> name
                }
            }
            else -> return line
        }
        val fields = line.split(' ').filterNot { it.startsWith("route=") || it.startsWith("kind=") }
        return label + " · " + fields.joinToString(" ")
    }
}
