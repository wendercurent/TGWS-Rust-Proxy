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
            // 1. Non-zero return code -> restart blocked, startNewInstance NOT called.
            var startedCount = 0
            var blockedOutcome: NativeStopOutcome? = null
            var cleanedUp = 0
            val failingCoordinator = NativeStopCoordinator(executor = executor, stopAction = { -2 })
            val resFail = ProxyServiceStopWiring.executeRestart(
                coordinator = failingCoordinator,
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.FAILED, resFail)
            assertEquals(NativeStopOutcome.FAILED, blockedOutcome)
            assertEquals(1, cleanedUp)
            assertEquals(0, startedCount)

            // 2. Already stopped (-1 with confirmed stopped) -> restart allowed.
            blockedOutcome = null
            val alreadyStoppedCoordinator = NativeStopCoordinator(
                executor = executor,
                stopAction = { -1 },
                isStoppedCheck = { true },
            )
            val resAlready = ProxyServiceStopWiring.executeRestart(
                coordinator = alreadyStoppedCoordinator,
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.ALREADY_STOPPED, resAlready)
            assertEquals(null, blockedOutcome)
            assertEquals(1, startedCount)

            // 3. Success (0) -> restart allowed.
            val okCoordinator = NativeStopCoordinator(executor = executor, stopAction = { 0 })
            val resOk = ProxyServiceStopWiring.executeRestart(
                coordinator = okCoordinator,
                isDestroyed = { false },
                onStoppedCleanup = { cleanedUp++ },
                onRestartBlocked = { blockedOutcome = it },
                onStartNewInstance = { startedCount++ },
            )
            assertEquals(NativeStopOutcome.SUCCESS, resOk)
            assertEquals(2, startedCount)
        } finally {
            executor.shutdownNow()
        }
    }
}
