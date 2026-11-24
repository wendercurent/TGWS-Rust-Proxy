package com.amurcanov.tgwsproxy

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds

class NativeStopCoordinatorTest {

    @Test
    fun successfulStopReturnsSuccessAndAllowsRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { 0 },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.SUCCESS, outcome)
            assertTrue(outcome.allowsRestart)
            assertTrue(outcome.isCleanStop)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun minusOneWithConfirmedStoppedReturnsAlreadyStoppedAndAllowsRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -1 },
                isStoppedCheck = { true },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.ALREADY_STOPPED, outcome)
            assertTrue(outcome.allowsRestart)
            assertTrue(outcome.isCleanStop)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun minusOneWhileStillActiveReturnsFailedAndBlocksRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -1 },
                isStoppedCheck = { false },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.FAILED, outcome)
            assertFalse(outcome.allowsRestart)
            assertFalse(outcome.isCleanStop)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun unexpectedNonZeroReturnCodeReturnsFailedAndBlocksRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -2 },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.FAILED, outcome)
            assertFalse(outcome.allowsRestart)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun failingStopReturnsFailedAndBlocksRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { throw IllegalStateException("stop failed") },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.FAILED, outcome)
            assertFalse(outcome.allowsRestart)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun linkageErrorReturnsFailedAndBlocksRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { throw UnsatisfiedLinkError("missing libtgwsproxy.so") },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.FAILED, outcome)
            assertFalse(outcome.allowsRestart)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun hangingStopReturnsTimeoutAndBlocksRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        val release = CountDownLatch(1)
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = {
                    release.await(2, TimeUnit.SECONDS)
                    0
                },
                timeout = 80.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.TIMEOUT, outcome)
            assertFalse(outcome.allowsRestart)
            assertTrue(coordinator.isStopActive())
        } finally {
            release.countDown()
            executor.shutdownNow()
        }
    }

    @Test
    fun cancelledWaiterReturnsCancelledAndBlocksRestart() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = {
                    started.countDown()
                    release.await(2, TimeUnit.SECONDS)
                    0
                },
                timeout = 2_000.milliseconds,
            )
            val observed = CompletableDeferred<NativeStopOutcome>()
            val job = async(Dispatchers.Default) {
                observed.complete(coordinator.requestStop("restart"))
            }
            assertTrue(started.await(1, TimeUnit.SECONDS))
            job.cancel()
            val outcome = observed.await()
            assertEquals(NativeStopOutcome.CANCELLED, outcome)
            assertFalse(outcome.allowsRestart)
        } finally {
            release.countDown()
            executor.shutdownNow()
        }
    }

    @Test
    fun concurrentRequestsCoalesceSingleNativeStopInvocation() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        val calls = AtomicInteger(0)
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        try {
            val coordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = {
                    calls.incrementAndGet()
                    started.countDown()
                    release.await(2, TimeUnit.SECONDS)
                    0
                },
                timeout = 2_000.milliseconds,
            )
            val first = async(Dispatchers.Default) { coordinator.requestStop("stop") }
            assertTrue(started.await(1, TimeUnit.SECONDS))
            val second = async(Dispatchers.Default) { coordinator.requestStop("restart") }
            delay(20)
            release.countDown()
            assertEquals(NativeStopOutcome.SUCCESS, first.await())
            assertEquals(NativeStopOutcome.SUCCESS, second.await())
            assertEquals(1, calls.get())
        } finally {
            release.countDown()
            executor.shutdownNow()
        }
    }

    @Test
    fun serviceRestartWiringBlocksStartOnNonZeroOrExceptionAndAllowsOnSuccessOrAlreadyStopped() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        try {
            // 1. Non-zero return code while listener still active -> NO stopped cleanup, NO restart!
            var startedCount = 0
            var blockedOutcome: NativeStopOutcome? = null
            var cleanedUp = 0
            val failingCoordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -2 },
                isStoppedCheck = { false },
                reconcileAttempts = 2,
                reconcileDelayMs = 10L,
            )
            val resFail = ProxyServiceStopWiring.executeRestart(
                coordinator = failingCoordinator,
                expectedGeneration = 1L,
                currentGeneration = { 1L },
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.FAILED, resFail)
            assertEquals(NativeStopOutcome.FAILED, blockedOutcome)
            assertEquals(0, cleanedUp)
            assertEquals(0, startedCount)

            // 2. Already stopped (-1 with confirmed stopped) -> cleanup + restart allowed.
            blockedOutcome = null
            val alreadyStoppedCoordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -1 },
                isStoppedCheck = { true },
            )
            val resAlready = ProxyServiceStopWiring.executeRestart(
                coordinator = alreadyStoppedCoordinator,
                expectedGeneration = 2L,
                currentGeneration = { 2L },
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.ALREADY_STOPPED, resAlready)
            assertEquals(null, blockedOutcome)
            assertEquals(1, cleanedUp)
            assertEquals(1, startedCount)

            // 3. Success (0) -> cleanup + restart allowed.
            val okCoordinator = NativeStopCoordinator(executor = executor, stopAction = { 0 })
            val resOk = ProxyServiceStopWiring.executeRestart(
                coordinator = okCoordinator,
                expectedGeneration = 3L,
                currentGeneration = { 3L },
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.SUCCESS, resOk)
            assertEquals(2, cleanedUp)
            assertEquals(2, startedCount)

            // 4. Stale lifecycleGeneration -> even on SUCCESS, MUST NOT start a new instance.
            val resStale = ProxyServiceStopWiring.executeRestart(
                coordinator = okCoordinator,
                expectedGeneration = 3L,
                currentGeneration = { 4L },
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.SUCCESS, resStale)
            assertEquals(2, startedCount)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun serviceStopWiringNeverPublishesStoppedWhileListenerActiveAndReconcilesWhenStopped() = runBlocking {
        val executor = Executors.newSingleThreadExecutor()
        val release = CountDownLatch(1)
        try {
            // 1. Hanging stop while listener stays active -> TIMEOUT, onConfirmedStopped NOT called.
            var confirmed = 0
            var incomplete: NativeStopOutcome? = null
            val hangingCoordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = {
                    release.await(2, TimeUnit.SECONDS)
                    0
                },
                isStoppedCheck = { false },
                timeout = 60.milliseconds,
                reconcileAttempts = 2,
                reconcileDelayMs = 10L,
            )
            val resTimeout = ProxyServiceStopWiring.executeStop(
                coordinator = hangingCoordinator,
                onConfirmedStopped = { confirmed++ },
                onStopIncomplete = { incomplete = it },
            )
            assertEquals(NativeStopOutcome.TIMEOUT, resTimeout)
            assertEquals(0, confirmed)
            assertEquals(NativeStopOutcome.TIMEOUT, incomplete)

            // 2. Reconciliation: stop returns -2, but isStoppedCheck confirms stopped on 2nd poll.
            val polls = AtomicInteger(0)
            incomplete = null
            val reconcilingCoordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -2 },
                isStoppedCheck = { polls.incrementAndGet() >= 2 },
                reconcileAttempts = 3,
                reconcileDelayMs = 10L,
            )
            val resReconciled = ProxyServiceStopWiring.executeStop(
                coordinator = reconcilingCoordinator,
                onConfirmedStopped = { confirmed++ },
                onStopIncomplete = { incomplete = it },
            )
            assertEquals(NativeStopOutcome.ALREADY_STOPPED, resReconciled)
            assertEquals(1, confirmed)
            assertEquals(null, incomplete)
        } finally {
            release.countDown()
            executor.shutdownNow()
        }
    }
}
