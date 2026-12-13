package com.amurcanov.tgwsproxy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ProxyPortTest {
    @Test
    fun rejectsValuesThatCannotBeSharedAsAListenerPort() {
        for (text in listOf("0", "00000", "-1", "65536", "99999", "", "abc")) {
            assertNull(text, parseProxyPort(text))
        }
    }

    @Test
    fun acceptsBoundariesAndExistingDecimalSettings() {
        assertEquals(1, parseProxyPort("1"))
        assertEquals(1443, parseProxyPort("01443"))
        assertEquals(65535, parseProxyPort("65535"))
    }
}
