package com.amurcanov.tgwsproxy

import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.core.preferencesOf
import androidx.datastore.preferences.core.stringPreferencesKey
import org.junit.Assert.*
import org.junit.Test

class RouteModeTest {
    @Test fun defaultsDoNotClaimAPersonalChoice() {
        assertEquals(RouteMode.AUTO, RouteMode.read(emptyPreferences()))
        // A legacy save of an unrelated option wrote both false defaults.
        assertEquals(RouteMode.AUTO, RouteMode.read(preferencesOf(
            booleanPreferencesKey("cf_plain_ws80") to false,
            booleanPreferencesKey("cf_ws80_wifi") to false
        )))
    }

    @Test fun perNetworkChoicesAndOverridesStayManualUntilAnExplicitSwitch() {
        for ((key, enabled) in listOf(
            "cf_ws80_wifi" to true, "cf_ws80_wifi_consented" to true, "cf_plain_ws80" to true,
            "cfproxy_enabled" to false, "is_dc_auto" to false, "sticky_routing" to false,
            "cf_h2_media" to true, "ws80_suggestion_never" to true, "custom_cf_domain_enabled" to true
        )) assertEquals(key, RouteMode.MANUAL, RouteMode.read(preferencesOf(booleanPreferencesKey(key) to enabled)))
        assertEquals(RouteMode.MANUAL, RouteMode.read(preferencesOf(stringPreferencesKey("worker_domains") to "relay.example")))
        for (choice in RouteMode.entries) assertEquals(choice, RouteMode.read(preferencesOf(
            RouteMode.key to choice.name, booleanPreferencesKey("cf_plain_ws80") to true
        )))
    }

    @Test fun strictAndUnknownPoliciesNeverEnablePlaintext() {
        assertEquals(RouteMode.TLS_ONLY, RouteMode.read(preferencesOf(RouteMode.key to "future")))
        val strict = RouteMode.TLS_ONLY.transportSettings(false, false, true, true, true, false)
        assertFalse(strict.tcpFallback || strict.plainWifi || strict.plainCellular)
        assertTrue(strict.cf && strict.sticky && strict.h2 && !strict.priority)
        assertEquals(2, strict.mode.nativeCode)
        val auto = RouteMode.AUTO.transportSettings(false, false, true, true, true, false)
        assertEquals(strict.copy(mode = RouteMode.AUTO, tcpFallback = true), auto)
        assertEquals(1, auto.mode.nativeCode)
        val manual = RouteMode.MANUAL.transportSettings(false, true, true, true, false, false)
        assertEquals(0, manual.mode.nativeCode)
        assertTrue(manual.plainCellular && !manual.plainWifi && !manual.sticky && manual.priority && !manual.h2)
    }
}
