package com.amurcanov.tgwsproxy

import java.util.concurrent.Executor
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class HotfixRegressionTest {
    @Test fun failedLibraryLoadAllowsServiceCleanupEvenOnRepeatedChecks() = runBlocking {
        // The JVM test runtime has no Android libtgwsproxy.
        val coordinator = NativeStopCoordinator(
            Executor { it.run() }, { NativeProxy.stopProxy() },
            { NativeProxy.connectionState() == ProxyConnectionState.STOPPED },
            reconcileAttempts = 1
        )
        repeat(2) {
            var cleaned = false
            ProxyServiceStopWiring.executeStop(coordinator, { cleaned = true }, {})
            assertTrue(cleaned)
        }
    }

    private val secret = "ab".repeat(16)

    @Test fun rejectUnusableAddresses() {
        for (host in listOf("999.999", "256.0.0.1", "127.0.0.", "00.0.0.0", "127.1", "a.b.c.d")) {
            assertNull(telegramProxyLink(host, 1443, secret))
        }
    }

    @Test fun wildcardExportsLocalDestinationAndExplicitLanStaysIntact() {
        assertEquals(telegramProxyLink("127.0.0.1", 1443, secret), telegramProxyLink("0.0.0.0", 1443, secret))
        assertTrue(telegramProxyLink("192.168.1.2", 1443, secret)!!.contains("server=192.168.1.2&"))
    }
}
