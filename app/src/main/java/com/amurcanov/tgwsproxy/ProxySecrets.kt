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
    fun read(snapshot: Preferences) = snapshot[key].orEmpty()
    val saved = store.data.map(::read)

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

internal fun validBindIp(host: String): Boolean {
    if (host == "::1") return true
    val parts = host.split('.')
    return parts.size == 4 && parts.all {
        it.length in 1..3 && (it.length == 1 || it.first() != '0') &&
            it.all { c -> c in '0'..'9' } && it.toInt() <= 255
    }
}

internal fun isLocalBind(host: String) = validBindIp(host) && (host.startsWith("127.") || host == "::1")

internal fun telegramProxyLink(host: String, port: Int?, secret: String): String? {
    if (port == null || port !in 1..65535 || !isValidProxySecret(secret)) return null
    if (!validBindIp(host)) return null
    val server = URLEncoder.encode(if (host == "0.0.0.0") "127.0.0.1" else host, "UTF-8")
    return "https://t.me/proxy?server=$server&port=$port&secret=dd$secret"
}
