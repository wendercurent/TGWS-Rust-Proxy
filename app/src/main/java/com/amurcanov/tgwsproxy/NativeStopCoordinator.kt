package com.amurcanov.tgwsproxy

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.Executor
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds

enum class NativeStopOutcome {
    SUCCESS,
    FAILED,
    TIMEOUT,
    CANCELLED;

    val allowsRestart: Boolean
        get() = this == SUCCESS
}

internal class NativeStopCoordinator(
    private val executor: Executor,
    private val stopAction: () -> Unit,
    private val timeout: Duration = 3_000L.milliseconds,
    private val onFailure: (reason: String, error: Throwable) -> Unit = { _, _ -> },
    private val onTimeout: (reason: String, timeoutMs: Long) -> Unit = { _, _ -> },
) {
    private val lock = Any()
    @Volatile
    private var activeStop: CompletableDeferred<NativeStopOutcome>? = null

    fun isStopActive(): Boolean = activeStop?.isActive == true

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
                            stopAction()
                            NativeStopOutcome.SUCCESS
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
}
