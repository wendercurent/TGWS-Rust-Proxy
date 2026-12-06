package com.amurcanov.tgwsproxy

import org.json.JSONObject

internal enum class Ws80SuggestionTarget {
    NONE,
    CELLULAR,
    WIFI,
}

internal data class Ws80SuggestionSnapshot(
    val networkKind: Int,
    val generation: Long,
    val secureFailures: Int,
    val workingRoutes: Int,
    val hasRecentPayload: Boolean,
    val cfEnabled: Boolean,
    val cfPlainWs80: Boolean,
    val cfWs80Wifi: Boolean = false,
) {
    companion object {
        const val NETWORK_WIFI = 1
        const val NETWORK_CELLULAR = 2

        fun parse(rawJson: String?): Ws80SuggestionSnapshot? {
            if (rawJson.isNullOrBlank()) return null
            return runCatching {
                val obj = JSONObject(rawJson)
                Ws80SuggestionSnapshot(
                    networkKind = obj.optInt("network", 0),
                    generation = obj.optLong("generation", 0L),
                    secureFailures = obj.optInt("secureFailures", 0),
                    workingRoutes = obj.optInt("workingRoutes", 0),
                    hasRecentPayload = !obj.isNull("lastPayloadSeconds"),
                    cfEnabled = obj.optBoolean("cfEnabled", false),
                    cfPlainWs80 = obj.optBoolean("cfPlainWs80", false),
                    cfWs80Wifi = obj.optBoolean("cfWs80Wifi", false),
                )
            }.getOrNull()
        }
    }
}

internal object Ws80SuggestionPolicy {
    const val MIN_SECURE_FAILURES = 3
    const val DISMISS_COOLDOWN_MS = 6L * 60L * 60L * 1000L

    fun suggestTarget(
        isRunning: Boolean,
        snapshot: Ws80SuggestionSnapshot?,
        savedCfPlainWs80: Boolean,
        savedCfWs80Wifi: Boolean = false,
        dismissedUntilMs: Long,
        neverSuggest: Boolean,
        acknowledgedGeneration: Long,
        nowMs: Long,
    ): Ws80SuggestionTarget {
        if (!isRunning || snapshot == null) return Ws80SuggestionTarget.NONE
        if (!snapshot.cfEnabled) return Ws80SuggestionTarget.NONE
        if (neverSuggest || nowMs < dismissedUntilMs) return Ws80SuggestionTarget.NONE
        if (snapshot.generation > 0L && snapshot.generation == acknowledgedGeneration) return Ws80SuggestionTarget.NONE
        if (snapshot.workingRoutes > 0 || snapshot.hasRecentPayload) return Ws80SuggestionTarget.NONE
        if (snapshot.secureFailures < MIN_SECURE_FAILURES) return Ws80SuggestionTarget.NONE
        return when (snapshot.networkKind) {
            Ws80SuggestionSnapshot.NETWORK_CELLULAR ->
                if (!savedCfPlainWs80 && !snapshot.cfPlainWs80) {
                    Ws80SuggestionTarget.CELLULAR
                } else {
                    Ws80SuggestionTarget.NONE
                }
            Ws80SuggestionSnapshot.NETWORK_WIFI ->
                if (!savedCfWs80Wifi && !snapshot.cfWs80Wifi) {
                    Ws80SuggestionTarget.WIFI
                } else {
                    Ws80SuggestionTarget.NONE
                }
            else -> Ws80SuggestionTarget.NONE
        }
    }

    fun shouldSuggest(
        isRunning: Boolean,
        snapshot: Ws80SuggestionSnapshot?,
        savedCfPlainWs80: Boolean,
        savedCfWs80Wifi: Boolean = false,
        dismissedUntilMs: Long,
        neverSuggest: Boolean,
        acknowledgedGeneration: Long,
        nowMs: Long,
    ): Boolean =
        suggestTarget(
            isRunning = isRunning,
            snapshot = snapshot,
            savedCfPlainWs80 = savedCfPlainWs80,
            savedCfWs80Wifi = savedCfWs80Wifi,
            dismissedUntilMs = dismissedUntilMs,
            neverSuggest = neverSuggest,
            acknowledgedGeneration = acknowledgedGeneration,
            nowMs = nowMs,
        ) != Ws80SuggestionTarget.NONE
}
