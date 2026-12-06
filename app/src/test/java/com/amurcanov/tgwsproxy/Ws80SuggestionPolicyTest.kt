package com.amurcanov.tgwsproxy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class Ws80SuggestionPolicyTest {

    private fun failingSnapshot(
        networkKind: Int = Ws80SuggestionSnapshot.NETWORK_CELLULAR,
        generation: Long = 3L,
        secureFailures: Int = 3,
        workingRoutes: Int = 0,
        hasRecentPayload: Boolean = false,
        cfEnabled: Boolean = true,
        cfPlainWs80: Boolean = false,
        cfWs80Wifi: Boolean = false,
    ) = Ws80SuggestionSnapshot(
        networkKind = networkKind,
        generation = generation,
        secureFailures = secureFailures,
        workingRoutes = workingRoutes,
        hasRecentPayload = hasRecentPayload,
        cfEnabled = cfEnabled,
        cfPlainWs80 = cfPlainWs80,
        cfWs80Wifi = cfWs80Wifi,
    )

    @Test
    fun suggestsCellularWhenAllCellularFailureConditionsHold() {
        assertEquals(
            Ws80SuggestionTarget.CELLULAR,
            Ws80SuggestionPolicy.suggestTarget(
                isRunning = true,
                snapshot = failingSnapshot(cfWs80Wifi = true),
                savedCfPlainWs80 = false,
                savedCfWs80Wifi = true,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
        assertTrue(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
    }

    @Test
    fun suggestsWifiWhenAllWifiSecureRoutesFailAndWifiWs80IsOff() {
        assertEquals(
            Ws80SuggestionTarget.WIFI,
            Ws80SuggestionPolicy.suggestTarget(
                isRunning = true,
                snapshot = failingSnapshot(
                    networkKind = Ws80SuggestionSnapshot.NETWORK_WIFI,
                    cfPlainWs80 = true,
                    cfWs80Wifi = false,
                ),
                savedCfPlainWs80 = true,
                savedCfWs80Wifi = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
        // Does not suggest Wi-Fi WS/80 when already enabled in settings or runtime snapshot.
        assertEquals(
            Ws80SuggestionTarget.NONE,
            Ws80SuggestionPolicy.suggestTarget(
                isRunning = true,
                snapshot = failingSnapshot(networkKind = Ws80SuggestionSnapshot.NETWORK_WIFI),
                savedCfPlainWs80 = false,
                savedCfWs80Wifi = true,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
        assertEquals(
            Ws80SuggestionTarget.NONE,
            Ws80SuggestionPolicy.suggestTarget(
                isRunning = true,
                snapshot = failingSnapshot(
                    networkKind = Ws80SuggestionSnapshot.NETWORK_WIFI,
                    cfWs80Wifi = true,
                ),
                savedCfPlainWs80 = false,
                savedCfWs80Wifi = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
    }

    @Test
    fun doesNotSuggestOnUnknownNetworkOrWhenStopped() {
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(networkKind = 0),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = false,
                snapshot = failingSnapshot(),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = false,
                snapshot = failingSnapshot(networkKind = Ws80SuggestionSnapshot.NETWORK_WIFI),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = 1_000_000L,
            )
        )
    }

    @Test
    fun doesNotSuggestWhenIdleOrHealthyRouteExistsOnCellularOrWifi() {
        for (net in listOf(Ws80SuggestionSnapshot.NETWORK_CELLULAR, Ws80SuggestionSnapshot.NETWORK_WIFI)) {
            assertFalse(
                Ws80SuggestionPolicy.shouldSuggest(
                    isRunning = true,
                    snapshot = failingSnapshot(networkKind = net, secureFailures = 0),
                    savedCfPlainWs80 = false,
                    dismissedUntilMs = 0L,
                    neverSuggest = false,
                    acknowledgedGeneration = 0L,
                    nowMs = 1_000_000L,
                )
            )
            assertFalse(
                Ws80SuggestionPolicy.shouldSuggest(
                    isRunning = true,
                    snapshot = failingSnapshot(networkKind = net, workingRoutes = 1),
                    savedCfPlainWs80 = false,
                    dismissedUntilMs = 0L,
                    neverSuggest = false,
                    acknowledgedGeneration = 0L,
                    nowMs = 1_000_000L,
                )
            )
            assertFalse(
                Ws80SuggestionPolicy.shouldSuggest(
                    isRunning = true,
                    snapshot = failingSnapshot(networkKind = net, hasRecentPayload = true),
                    savedCfPlainWs80 = false,
                    dismissedUntilMs = 0L,
                    neverSuggest = false,
                    acknowledgedGeneration = 0L,
                    nowMs = 1_000_000L,
                )
            )
        }
    }

    @Test
    fun respectsWs80ConsentDismissalCooldownAndAcknowledgedGeneration() {
        val now = 1_000_000L
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(cfPlainWs80 = true),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = now,
            )
        )
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(),
                savedCfPlainWs80 = true,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = now,
            )
        )
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(),
                savedCfPlainWs80 = false,
                dismissedUntilMs = now + 60_000L,
                neverSuggest = false,
                acknowledgedGeneration = 0L,
                nowMs = now,
            )
        )
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = true,
                acknowledgedGeneration = 0L,
                nowMs = now,
            )
        )
        // Acknowledged for generation 3 -> does not spam on generation 3, but can suggest again on a new generation 4.
        assertFalse(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(generation = 3L),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 3L,
                nowMs = now,
            )
        )
        assertTrue(
            Ws80SuggestionPolicy.shouldSuggest(
                isRunning = true,
                snapshot = failingSnapshot(generation = 4L),
                savedCfPlainWs80 = false,
                dismissedUntilMs = 0L,
                neverSuggest = false,
                acknowledgedGeneration = 3L,
                nowMs = now,
            )
        )
    }
}
