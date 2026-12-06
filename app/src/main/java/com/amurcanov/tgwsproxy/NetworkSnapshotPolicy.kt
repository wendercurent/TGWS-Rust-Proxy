package com.amurcanov.tgwsproxy

internal data class NetworkSnapshot(
    val networkHandle: Long?,
    val transport: Int,
    val validated: Boolean,
    val hasInternet: Boolean,
    val links: Pair<List<String>, List<String>>?,
)

internal sealed class NetworkTransition {
    data object Unchanged : NetworkTransition()
    data class Notify(val transport: Int, val replaced: Boolean) : NetworkTransition()
}

internal object NetworkSnapshotPolicy {
    /**
     * Canonicalizes LinkProperties addresses and DNS servers so benign Android LTE
     * jitter (reordered DNS servers, link-local fe80:: / 169.254.x.x entries, or
     * LinkAddress flag suffixes) does not trigger spurious network-epoch bumps that
     * wipe learned Rust route health and DNS caches.
     */
    fun normalizeLinks(
        linkAddresses: Collection<String>,
        dnsServers: Collection<String>,
    ): Pair<List<String>, List<String>> {
        val normalizedAddrs = linkAddresses
            .asSequence()
            .map { it.trim().substringBefore(' ') }
            .filter { addr ->
                addr.isNotEmpty() &&
                    !addr.startsWith("fe80:", ignoreCase = true) &&
                    !addr.startsWith("169.254.")
            }
            .distinct()
            .sorted()
            .toList()
        val normalizedDns = dnsServers
            .asSequence()
            .map { it.trim() }
            .filter { it.isNotEmpty() }
            .distinct()
            .sorted()
            .toList()
        return normalizedAddrs to normalizedDns
    }

    fun legacyNetworkHandle(uniqueNetworkId: Int?, connectedType: Int?): Long? {
        // Keep a type-only observation out of the range of actual Network hash codes.
        return uniqueNetworkId?.toLong() ?: connectedType?.let { Long.MIN_VALUE + it }
    }

    fun isNetworkAvailable(snapshot: NetworkSnapshot): Boolean {
        return snapshot.networkHandle != null && (snapshot.hasInternet || snapshot.validated)
    }

    fun evaluate(
        previous: NetworkSnapshot?,
        current: NetworkSnapshot,
        observedDefault: Long? = null,
    ): NetworkTransition {
        if (previous == null) {
            return NetworkTransition.Notify(
                transport = current.transport,
                replaced = current.networkHandle != null,
            )
        }
        // A short-lived default may have been replaced again before the main thread ran.
        // Advance the epoch using the actual current route in that case as well.
        val interveningDefault = observedDefault != null && current.networkHandle != null &&
            observedDefault != current.networkHandle
        if (previous.networkHandle != current.networkHandle || interveningDefault) {
            return NetworkTransition.Notify(
                transport = current.transport,
                replaced = true,
            )
        }
        if (previous.transport != current.transport || previous.links != current.links) {
            return NetworkTransition.Notify(
                transport = current.transport,
                replaced = false,
            )
        }
        // WAN recovered on the same Network association: advance native epoch to clear
        // stale cooldowns and idle sockets without forcing handover on healthy relays.
        if (!previous.validated && current.validated && current.networkHandle != null) {
            return NetworkTransition.Notify(
                transport = current.transport,
                replaced = false,
            )
        }
        return NetworkTransition.Unchanged
    }
}
