package com.amurcanov.tgwsproxy

import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey

/** A durable product setting. Native codes are part of the JNA contract, never use enum ordinals. */
internal enum class RouteMode(val label: Int, val description: Int, val nativeCode: Int) {
    AUTO(R.string.route_auto, R.string.route_auto_desc, 1),
    TLS_ONLY(R.string.route_tls_only, R.string.route_tls_desc, 2),
    MANUAL(R.string.route_manual, R.string.route_manual_desc, 0);

    companion object {
        val key = stringPreferencesKey("proxy_route_mode_v1")

        fun read(prefs: Preferences): RouteMode {
            prefs[key]?.let { saved ->
                // An unknown persisted policy must never become a plaintext-capable policy.
                return entries.firstOrNull { it.name == saved } ?: TLS_ONLY
            }
            // The old saveAll wrote both WS/80 flags on every settings edit. Their default
            // false values say nothing about an explicit refusal. Preserve custom routing
            // and explicit legacy choices, without treating them as blanket consent.
            fun flag(name: String) = prefs[booleanPreferencesKey(name)]
            if (flag("cfproxy_enabled") == false || flag("is_dc_auto") == false ||
                flag("sticky_routing") == false || flag("custom_cf_domain_enabled") == true ||
                !prefs[stringPreferencesKey("worker_domains")].isNullOrBlank() ||
                flag("cf_ws80_wifi_consented") == true || flag("cf_ws80_wifi") == true ||
                flag("cf_plain_ws80") == true || flag("cf_h2_media") == true ||
                flag("ws80_suggestion_never") == true
            ) return MANUAL
            return AUTO
        }
    }
}

internal data class TransportSettings(
    val mode: RouteMode,
    val sticky: Boolean,
    val cf: Boolean,
    val priority: Boolean,
    val plainCellular: Boolean,
    val plainWifi: Boolean,
    val h2: Boolean,
    val tcpFallback: Boolean
)

internal fun RouteMode.transportSettings(
    sticky: Boolean, cf: Boolean, priority: Boolean, cellular: Boolean, wifi: Boolean, h2: Boolean
): TransportSettings = when (this) {
    RouteMode.MANUAL -> TransportSettings(this, sticky, cf, priority, cellular, wifi, h2, true)
    // Rust enables the HTTP reserve only when needed. Never force plaintext on mobile.
    else -> TransportSettings(this, true, true, false, false, false, true, this == RouteMode.AUTO)
}
