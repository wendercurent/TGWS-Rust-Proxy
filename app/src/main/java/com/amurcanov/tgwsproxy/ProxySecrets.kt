package com.amurcanov.tgwsproxy

import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.stringPreferencesKey
import java.net.URLEncoder
import java.security.SecureRandom
import kotlinx.coroutines.flow.map

internal class ProxySecrets(private val store: DataStore<Preferences>) {
    private val key = stringPreferencesKey("secret_key")
    val saved = store.data.map { it[key].orEmpty() }

    suspend fun getOrCreate(): String {
        val committed = store.edit { preferences ->
            val current = preferences[key].orEmpty().trim()
            if (!isValidProxySecret(current)) {
                preferences[key] = generate()
            } else if (current != preferences[key]) {
                preferences[key] = current
            }
        }
        return checkNotNull(committed[key])
    }

    suspend fun rotate() {
        store.edit { it[key] = generate() }
    }

    private fun generate(): String =
        ByteArray(16).also { SecureRandom().nextBytes(it) }.joinToString("") { "%02x".format(it) }
}

internal fun isValidProxySecret(value: String): Boolean =
    value.length == 32 && value.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }

internal fun telegramProxyLink(host: String, port: Int?, secret: String): String? {
    if (port == null || port !in 1..65535 || !isValidProxySecret(secret)) return null
    val server = URLEncoder.encode(host.trim().ifEmpty { "127.0.0.1" }, "UTF-8")
    return "https://t.me/proxy?server=$server&port=$port&secret=dd$secret"
}
