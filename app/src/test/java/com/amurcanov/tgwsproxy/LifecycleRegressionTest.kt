package com.amurcanov.tgwsproxy

import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.io.IOException

class LifecycleRegressionTest {
    @Test
    fun bootIsOptInAndNeverReplaysTheCurrentBootOrStartsASecondListener() {
        assertFalse(shouldStartAfterBoot(false, 42, 41, false))
        assertTrue(shouldStartAfterBoot(true, 42, 41, false))
        assertFalse(shouldStartAfterBoot(true, 42, 42, false))
        assertFalse(shouldStartAfterBoot(true, 42, 41, true))
        assertTrue(shouldStartAfterBoot(true, 43, 42, false))
        // Legacy devices have no Settings.Global.BOOT_COUNT.
        assertTrue(shouldStartAfterBoot(true, -1, -1, false))
    }

    @Test
    fun manifestRequiresUnlockedBootAndKeepsTheProxyIndependentOfTheTask() {
        val manifest = File("src/main/AndroidManifest.xml").readText()
        val receiver = manifest.substringAfter(".BootReceiver\"").substringBefore("</receiver>")
        assertTrue(receiver.contains("android.intent.action.BOOT_COMPLETED"))
        assertTrue(receiver.contains("android:exported=\"false\""))
        assertFalse(receiver.contains("LOCKED_BOOT_COMPLETED"))
        assertFalse(receiver.contains("QUICKBOOT_POWERON"))
        assertTrue(manifest.contains("android.permission.RECEIVE_BOOT_COMPLETED"))
        assertTrue(manifest.contains("android.permission.FOREGROUND_SERVICE_SPECIAL_USE"))
        val proxy = manifest.substringAfter(".ProxyService\"").substringBefore("</service>")
        assertTrue(proxy.contains("android:stopWithTask=\"false\""))
        assertTrue(proxy.contains("android:foregroundServiceType=\"specialUse\""))
    }

    @Test
    fun developerLogIsReachableInProductionAndDoesNotSpawnALogcatReader() {
        val activity = File("src/main/java/com/amurcanov/tgwsproxy/MainActivity.kt").readText()
        val branch = activity.substringAfter("NavItem.Logs ->").lineSequence().first()
        assertTrue(branch.contains("LogsTab("))
        assertFalse(branch.contains("BuildConfig.DEBUG"))
        assertFalse(activity.contains("ProcessBuilder(\"logcat\""))
    }

    @Test
    fun emptyFailureRecoveryAndFreshEventsUseOneSourceAcrossSubscribers() = runBlocking {
        val mode = MutableStateFlow(false)
        val starts = mutableListOf<Boolean>()
        val pending = ArrayDeque<String>()
        var fail = true
        val journal = EventJournal({ starts += it }) {
            if (fail) error("synthetic read failure")
            pending.removeFirstOrNull().orEmpty()
        }
        val observer = launch { journal.observe(mode) }
        val firstView = launch { journal.state.collect {} }
        try {
            withTimeout(5_000) {
                assertEquals(LogStatus.LOADING, journal.state.value.status)
                mode.value = true
                journal.state.first { it.status == LogStatus.FAILED }
                fail = false
                journal.retry()
                assertTrue(journal.state.first { it.status == LogStatus.READY }.entries.isEmpty())
                pending += "stage=route_pinned kind=CfWss secure=false dc=2 media=false"
                val item = journal.state.first { it.entries.isNotEmpty() }.entries.single()
                assertTrue(item.message.startsWith("CF WS/80"))
                assertFalse(item.message.contains("WSS"))
                firstView.cancelAndJoin()
                pending += "stage=route_pinned kind=DirectWss secure=true dc=2 media=false"
                val returned = journal.state.first { it.entries.size == 2 }
                assertTrue(returned.entries.last().message.startsWith("Direct WSS/443"))
                assertEquals(listOf(true), starts)
                journal.clear()
                journal.state.first { it.status == LogStatus.READY && it.entries.isEmpty() }
                mode.value = false
                journal.state.first { it.status == LogStatus.LOADING }
                assertEquals(listOf(true, false), starts)
                journal.record(ServiceEvent.START_FAILED)
                mode.value = true
                assertTrue(journal.state.first { it.status == LogStatus.READY }.entries.isEmpty())
                assertEquals(listOf(true, false, true), starts)
            }
        } finally {
            firstView.cancelAndJoin()
            observer.cancelAndJoin()
        }
        assertEquals(listOf(true, false, true, false), starts)
    }

    @Test
    fun developerPreferenceReadFailureIsVisibleAndRetriedOnlyByRequest() = runBlocking {
        var reads = 0
        val switches = mutableListOf<Boolean>()
        val journal = EventJournal({ switches += it }) { "" }
        val mode = flow {
            if (++reads == 1) throw IOException("synthetic preference failure")
            emit(true)
            awaitCancellation()
        }
        val observer = launch { journal.observe(mode) }
        try {
            withTimeout(5_000) {
                journal.state.first { it.status == LogStatus.FAILED }
                assertEquals(1, reads)
                assertTrue(switches.isEmpty())
                journal.retry()
                journal.state.first { it.status == LogStatus.READY }
                assertEquals(2, reads)
                assertEquals(listOf(true), switches)
            }
        } finally {
            observer.cancelAndJoin()
        }
        assertEquals(listOf(true, false), switches)
    }

    @Test
    fun burstIsBoundedAndOnlyAdjacentIdenticalEventsAreMerged() = runBlocking {
        val mode = MutableStateFlow(true)
        val journal = EventJournal({}) { "" }
        val observer = launch { journal.observe(mode) }
        try {
            withTimeout(5_000) {
                journal.state.first { it.status == LogStatus.READY }
                repeat(400) {
                    journal.record(ServiceEvent.START)
                    journal.record(ServiceEvent.LISTENING)
                }
                journal.record(ServiceEvent.LISTENING)
                val entries = journal.state.first { it.entries.size == 120 }.entries
                assertEquals(120, entries.map { it.key }.distinct().size)
                assertEquals(2, entries.last().count)
            }
        } finally {
            observer.cancelAndJoin()
        }
    }
}
