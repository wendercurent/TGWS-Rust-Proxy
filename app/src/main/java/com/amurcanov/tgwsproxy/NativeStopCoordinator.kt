package com.amurcanov.tgwsproxy

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.Executor
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds

/**
 * Explicit outcome of native `StopProxy()` invocation:
 * - [SUCCESS]: native `StopProxy()` returned `0` (active instance stopped and listener released).
 * - [ALREADY_STOPPED]: native `StopProxy()` returned `-1` (or bounded reconciliation confirmed)
 *   and `getProxyStatus() == 0` confirmed no active instance.
 * - [FAILED]: native `StopProxy()` threw an exception/`LinkageError` or returned an unexpected
 *   non-zero code (or `-1` while still running).
 * - [TIMEOUT]: native `StopProxy()` did not finish within the bounded wait budget and the native
 *   instance could not be confirmed stopped.
 * - [CANCELLED]: waiting coroutine was cancelled before completion and the native instance could
 *   not be confirmed stopped.
 */
enum class NativeStopOutcome {
    SUCCESS,
    ALREADY_STOPPED,
    FAILED,
    TIMEOUT,
    CANCELLED;

    val allowsRestart: Boolean
        get() = this == SUCCESS || this == ALREADY_STOPPED

    val isCleanStop: Boolean
        get() = this == SUCCESS || this == ALREADY_STOPPED
}

internal class NativeStopCoordinator(
    private val executor: Executor,
    private val stopAction: () -> Int,
    private val isStoppedCheck: () -> Boolean = { true },
    private val timeout: Duration = 3_000L.milliseconds,
    private val reconcileAttempts: Int = 3,
    private val reconcileDelayMs: Long = 50L,
    private val onFailure: (reason: String, error: Throwable) -> Unit = { _, _ -> },
    private val onTimeout: (reason: String, timeoutMs: Long) -> Unit = { _, _ -> },
) {
    private val lock = Any()
    @Volatile
    private var activeStop: CompletableDeferred<NativeStopOutcome>? = null

    fun isStopActive(): Boolean = activeStop?.isActive == true

    fun isStoppedConfirmed(): Boolean {
        return try {
            isStoppedCheck()
        } catch (_: Throwable) {
            false
        }
    }

    fun queueStop(reason: String): Deferred<NativeStopOutcome> {
        synchronized(lock) {
            activeStop?.takeIf { it.isActive }?.let { return it }
            val completed = CompletableDeferred<NativeStopOutcome>()
            activeStop = completed
            try {
                executor.execute {
                    val outcome = if (completed.isCancelled) {
                        NativeStopOutcome.CANCELLED
                    } else {
                        try {
                            val code = stopAction()
                            classifyStopCode(reason, code)
                        } catch (e: Exception) {
                            onFailure(reason, e)
                            NativeStopOutcome.FAILED
                        } catch (e: LinkageError) {
                            onFailure(reason, e)
                            NativeStopOutcome.FAILED
                        }
                    }
                    synchronized(lock) {
                        if (activeStop === completed) {
                            activeStop = null
                        }
                    }
                    completed.complete(outcome)
                }
            } catch (e: Throwable) {
                if (activeStop === completed) {
                    activeStop = null
                }
                onFailure(reason, e)
                completed.complete(NativeStopOutcome.FAILED)
            }
            return completed
        }
    }

    private fun classifyStopCode(reason: String, code: Int): NativeStopOutcome {
        return when (code) {
            0 -> NativeStopOutcome.SUCCESS
            -1 -> {
                val confirmedStopped = isStoppedConfirmed()
                if (confirmedStopped) {
                    NativeStopOutcome.ALREADY_STOPPED
                } else {
                    onFailure(
                        reason,
                        IllegalStateException("StopProxy returned -1 but proxy status is still active")
                    )
                    NativeStopOutcome.FAILED
                }
            }
            else -> {
                onFailure(reason, IllegalStateException("StopProxy returned non-zero code $code"))
                NativeStopOutcome.FAILED
            }
        }
    }

    suspend fun requestStop(reason: String): NativeStopOutcome {
        val completed = queueStop(reason)
        return try {
            val result = withTimeoutOrNull(timeout) {
                completed.await()
            }
            if (result == null) {
                onTimeout(reason, timeout.inWholeMilliseconds)
                NativeStopOutcome.TIMEOUT
            } else {
                result
            }
        } catch (_: CancellationException) {
            NativeStopOutcome.CANCELLED
        }
    }

    /**
     * Requests a native stop and, if the outcome is uncertain ([TIMEOUT] or [FAILED]), performs
     * a bounded reconciliation poll against [isStoppedCheck] to verify whether the native
     * instance actually released its listener. Never claims [ALREADY_STOPPED] unless
     * [isStoppedCheck] explicitly returns `true`.
     */
    suspend fun requestStopAndReconcile(reason: String): NativeStopOutcome {
        val outcome = requestStop(reason)
        if (outcome.isCleanStop || outcome == NativeStopOutcome.CANCELLED) {
            return outcome
        }
        val attempts = reconcileAttempts.coerceAtLeast(1)
        for (i in 0 until attempts) {
            if (isStoppedConfirmed()) {
                return NativeStopOutcome.ALREADY_STOPPED
            }
            if (i + 1 < attempts && reconcileDelayMs > 0L) {
                try {
                    delay(reconcileDelayMs)
                } catch (_: CancellationException) {
                    return NativeStopOutcome.CANCELLED
                }
            }
        }
        return outcome
    }
}

/**
 * Shared service-level restart/stop decision wiring used by [ProxyService] and covered directly
 * by JVM integration tests without requiring Robolectric/Android framework mocks.
 */
internal object ProxyServiceStopWiring {
    suspend fun executeRestart(
        coordinator: NativeStopCoordinator,
        expectedGeneration: Long = 0L,
        currentGeneration: () -> Long = { expectedGeneration },
        isDestroyed: () -> Boolean,
        onStoppedCleanup: () -> Unit,
        onRestartBlocked: (NativeStopOutcome) -> Unit,
        onStartNewInstance: () -> Unit,
    ): NativeStopOutcome {
        val outcome = coordinator.requestStopAndReconcile("restart")
        val staleGeneration = currentGeneration() != expectedGeneration
        if (!outcome.allowsRestart) {
            // Native listener is NOT confirmed stopped: never run stopped-cleanup, never
            // publish STOPPED, and never start a second instance over the active one.
            if (!isDestroyed() && !staleGeneration) {
                onRestartBlocked(outcome)
            }
            return outcome
        }
        // Native instance IS confirmed stopped (SUCCESS or ALREADY_STOPPED).
        onStoppedCleanup()
        if (isDestroyed() || staleGeneration) {
            return outcome
        }
        onStartNewInstance()
        return outcome
    }

    suspend fun executeStop(
        coordinator: NativeStopCoordinator,
        onConfirmedStopped: () -> Unit,
        onStopIncomplete: (NativeStopOutcome) -> Unit,
    ): NativeStopOutcome {
        val outcome = coordinator.requestStopAndReconcile("stop")
        if (outcome.isCleanStop) {
            onConfirmedStopped()
        } else {
            // Native listener could not be confirmed stopped: keep foreground service and
            // wakelock intact so the user can retry stopping and state stays honest.
            onStopIncomplete(outcome)
        }
        return outcome
    }
}
