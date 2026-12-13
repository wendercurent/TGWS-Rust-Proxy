package com.amurcanov.tgwsproxy

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProxyControllerSecretTest {

    @Test
    fun acceptsValid32HexSecrets() {
        assertTrue(isValidProxySecret("0123456789abcdef0123456789abcdef"))
        assertTrue(isValidProxySecret("ABCDEF0123456789abcdef0123456789"))
    }

    @Test
    fun rejectsEmptyShortLongAndNonHexSecrets() {
        assertFalse(isValidProxySecret(""))
        assertFalse(isValidProxySecret("0123456789abcdef"))
        assertFalse(isValidProxySecret("0123456789abcdef0123456789abcdef00"))
        assertFalse(isValidProxySecret("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"))
        assertFalse(isValidProxySecret("\u0660".repeat(32)))
        assertFalse(isValidProxySecret("\u0966".repeat(32)))
    }
}
