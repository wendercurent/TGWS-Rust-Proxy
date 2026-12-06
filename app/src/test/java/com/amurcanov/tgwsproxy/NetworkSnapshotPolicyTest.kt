package com.amurcanov.tgwsproxy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NetworkSnapshotPolicyTest {

    private val wifiLinks = listOf("192.168.1.10/24") to listOf("192.168.1.1")
    private val lteLinks = listOf("10.0.0.2/32") to listOf("8.8.8.8")

    @Test
    fun validatedRecoveryOnSameWifiTriggersNonHandoverEpochBump() {
        val unvalidated = NetworkSnapshot(
            networkHandle = 100L,
            transport = 1,
            validated = false,
            hasInternet = true,
            links = wifiLinks,
        )
        val validated = unvalidated.copy(validated = true)

        assertEquals(
            NetworkTransition.Notify(transport = 1, replaced = false),
            NetworkSnapshotPolicy.evaluate(unvalidated, validated),
        )
    }

    @Test
    fun losingValidationOnSameNetworkDoesNotChurnUntilRecovery() {
        val validated = NetworkSnapshot(
            networkHandle = 100L,
            transport = 1,
            validated = true,
            hasInternet = true,
            links = wifiLinks,
        )
        val unvalidated = validated.copy(validated = false)

        assertEquals(
            NetworkTransition.Unchanged,
            NetworkSnapshotPolicy.evaluate(validated, unvalidated),
        )
        assertEquals(
            NetworkTransition.Notify(transport = 1, replaced = false),
            NetworkSnapshotPolicy.evaluate(unvalidated, validated),
        )
    }

    @Test
    fun wifiToLteHandoverSetsReplacedTrue() {
        val wifi = NetworkSnapshot(100L, 1, validated = true, hasInternet = true, links = wifiLinks)
        val lte = NetworkSnapshot(200L, 2, validated = true, hasInternet = true, links = lteLinks)

        assertEquals(
            NetworkTransition.Notify(transport = 2, replaced = true),
            NetworkSnapshotPolicy.evaluate(wifi, lte),
        )
    }

    @Test
    fun duplicateCallbackIsIgnored() {
        val wifi = NetworkSnapshot(100L, 1, validated = true, hasInternet = true, links = wifiLinks)
        assertEquals(
            NetworkTransition.Unchanged,
            NetworkSnapshotPolicy.evaluate(wifi, wifi.copy()),
        )
    }

    @Test
    fun offlineSnapshotMarksNetworkUnavailable() {
        val offline = NetworkSnapshot(null, 0, validated = false, hasInternet = false, links = null)
        assertFalse(NetworkSnapshotPolicy.isNetworkAvailable(offline))

        val online = NetworkSnapshot(100L, 1, validated = true, hasInternet = true, links = wifiLinks)
        assertTrue(NetworkSnapshotPolicy.isNetworkAvailable(online))
    }

    @Test
    fun dnsReorderingAndLinkLocalChurnDoNotTriggerSpuriousEpochBumps() {
        val before = NetworkSnapshot(
            networkHandle = 200L,
            transport = 2,
            validated = true,
            hasInternet = true,
            links = NetworkSnapshotPolicy.normalizeLinks(
                linkAddresses = listOf("fe80::1/64", "10.0.0.2/32"),
                dnsServers = listOf("8.8.8.8", "1.1.1.1"),
            ),
        )
        val reordered = before.copy(
            links = NetworkSnapshotPolicy.normalizeLinks(
                linkAddresses = listOf("10.0.0.2/32", "fe80::abcd/64", "169.254.1.2/16"),
                dnsServers = listOf("1.1.1.1", "8.8.8.8", "1.1.1.1"),
            ),
        )
        assertEquals(
            NetworkTransition.Unchanged,
            NetworkSnapshotPolicy.evaluate(before, reordered),
        )

        val realDnsChange = before.copy(
            links = NetworkSnapshotPolicy.normalizeLinks(
                linkAddresses = listOf("10.0.0.2/32"),
                dnsServers = listOf("1.1.1.1", "9.9.9.9"),
            ),
        )
        assertEquals(
            NetworkTransition.Notify(transport = 2, replaced = false),
            NetworkSnapshotPolicy.evaluate(before, realDnsChange),
        )
    }

    @Test
    fun wifiToOfflineToLteToWifiSequenceEmitsReplacedHandovers() {
        val wifi = NetworkSnapshot(100L, 1, validated = true, hasInternet = true, links = wifiLinks)
        val offline = NetworkSnapshot(null, 0, validated = false, hasInternet = false, links = null)
        val lte = NetworkSnapshot(200L, 2, validated = true, hasInternet = true, links = lteLinks)
        val wifi2 = NetworkSnapshot(300L, 1, validated = true, hasInternet = true, links = wifiLinks)

        assertEquals(
            NetworkTransition.Notify(transport = 0, replaced = true),
            NetworkSnapshotPolicy.evaluate(wifi, offline),
        )
        assertEquals(
            NetworkTransition.Notify(transport = 2, replaced = true),
            NetworkSnapshotPolicy.evaluate(offline, lte),
        )
        assertEquals(
            NetworkTransition.Notify(transport = 1, replaced = true),
            NetworkSnapshotPolicy.evaluate(lte, wifi2),
        )
    }

    @Test
    fun legacyObservationsDistinguishTypeOnlyConnectivityFromLoss() {
        val wifi = NetworkSnapshot(NetworkSnapshotPolicy.legacyNetworkHandle(null, 1), 1, false, true, null)
        val cellular = NetworkSnapshot(NetworkSnapshotPolicy.legacyNetworkHandle(null, 0), 2, false, true, null)
        val disconnected = NetworkSnapshot(NetworkSnapshotPolicy.legacyNetworkHandle(null, null), 0, false, false, null)
        assertEquals(true, NetworkSnapshotPolicy.isNetworkAvailable(wifi))
        assertEquals(NetworkTransition.Notify(2, replaced = true), NetworkSnapshotPolicy.evaluate(wifi, cellular))
        assertEquals(NetworkTransition.Notify(0, replaced = true), NetworkSnapshotPolicy.evaluate(cellular, disconnected))
        assertEquals(false, NetworkSnapshotPolicy.isNetworkAvailable(disconnected))
        assertEquals(42L, NetworkSnapshotPolicy.legacyNetworkHandle(42, 1))
    }

    @Test
    fun shortLivedDefaultInvalidatesSocketsEvenIfThePreviousNetworkIsCurrentAgain() {
        val wifi = NetworkSnapshot(1L, 1, true, true, null)
        assertEquals(NetworkTransition.Notify(1, replaced = true), NetworkSnapshotPolicy.evaluate(wifi, wifi, 2L))
        assertEquals(NetworkTransition.Unchanged, NetworkSnapshotPolicy.evaluate(wifi, wifi, 1L))
    }
}
