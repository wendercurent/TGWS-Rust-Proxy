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
                stopAction = { },
                timeout = 500.milliseconds,
            )
            val outcome = coordinator.requestStop("restart")
            assertEquals(NativeStopOutcome.SUCCESS, outcome)
            assertTrue(outcome.allowsRestart)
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
                stopAction = { release.await(2, TimeUnit.SECONDS) },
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
}
