package com.amurcanov.tgwsproxy

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.emptyPreferences
import androidx.datastore.preferences.core.stringPreferencesKey
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.yield
import org.junit.Assert.*
import org.junit.Test

class ProxySecretsTest {
    // Defer writes by one coroutine turn, as a storage actor may do on disk.
    private class QueuedStore : DataStore<Preferences> {
        override val data = MutableStateFlow(emptyPreferences())
        private val writer = Mutex()
        override suspend fun updateData(transform: suspend (Preferences) -> Preferences): Preferences {
            yield()
            return writer.withLock { transform(data.value).also { data.value = it } }
        }
    }

    @Test
    fun firstLaunchAndServiceStartShareOnePersistedSecret() = runBlocking {
        val store = QueuedStore()
        val callers = List(3) { ProxySecrets(store) }
        val returned = callers.map { async { it.getOrCreate() } }.awaitAll()
        val saved = callers.first().saved.first()
        assertTrue(isValidProxySecret(saved))
        assertTrue("Every caller must use the persisted listener secret", returned.all { it == saved })
    }

    @Test
    fun repairsMalformedLegacyKeyBeforeSharingALink() = runBlocking {
        val store = QueuedStore()
        store.edit { it[stringPreferencesKey("secret_key")] = "invalid" }
        val secrets = ProxySecrets(store)
        assertNull(telegramProxyLink("127.0.0.1", 1443, secrets.saved.first()))
        val generated = secrets.getOrCreate()
        assertTrue(isValidProxySecret(generated))
        assertEquals(generated, secrets.saved.first())
        assertEquals("https://t.me/proxy?server=127.0.0.1&port=1443&secret=dd$generated",
            telegramProxyLink("127.0.0.1", 1443, generated))
    }

    @Test
    fun linkRequiresAPortAndASecret() {
        val valid = "ABCDEF0123456789ABCDEF0123456789"
        assertNull(telegramProxyLink("127.0.0.1", null, valid))
        assertNull(telegramProxyLink("127.0.0.1", 0, valid))
        assertNull(telegramProxyLink("127.0.0.1", 65536, valid))
        assertNull(telegramProxyLink("127.0.0.1", 1443, ""))
        assertEquals("https://t.me/proxy?server=%3A%3A1&port=65535&secret=dd$valid",
            telegramProxyLink("::1", 65535, valid))
    }

    @Test
    fun delayedInitializationAfterRotationKeepsTheReplacement() = runBlocking {
        val store = QueuedStore()
        val ui = ProxySecrets(store)
        val controller = ProxySecrets(store)
        val previous = "ABCDEF0123456789ABCDEF0123456789"
        store.edit { it[stringPreferencesKey("secret_key")] = previous }
        assertEquals(previous, controller.getOrCreate())
        ui.rotate()
        val replacement = ui.saved.first()
        assertNotEquals(previous, replacement)
        assertEquals(replacement, controller.getOrCreate())
        assertEquals(replacement, ui.saved.first())
    }
}
