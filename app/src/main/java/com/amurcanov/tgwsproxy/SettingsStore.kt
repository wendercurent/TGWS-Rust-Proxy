package com.amurcanov.tgwsproxy

import android.content.Context
import androidx.datastore.core.DataStore
import androidx.datastore.preferences.core.Preferences
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import androidx.datastore.preferences.core.intPreferencesKey
import androidx.datastore.preferences.core.longPreferencesKey
import androidx.datastore.preferences.core.stringPreferencesKey
import androidx.datastore.preferences.preferencesDataStore
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map

private val Context.dataStore: DataStore<Preferences> by preferencesDataStore(name = "proxy_settings")
internal const val DEFAULT_THEME_PALETTE = "indigo"

class SettingsStore(private val context: Context) {

    companion object {
        const val DEFAULT_DIRECT_DC2_IP = "149.154.167.220"
        const val DEFAULT_DIRECT_DC4_IP = "149.154.167.220"
        private const val LEGACY_DIRECT_DC_IP = "149.154.167.220"
        const val DEFAULT_LOG_SHOW_INFO = true
        const val DEFAULT_LOG_SHOW_ERROR = true
    }

    private object Keys {
        val THEME_MODE = stringPreferencesKey("theme_mode")
        val IS_DYNAMIC_COLOR = booleanPreferencesKey("is_dynamic_color")
        val THEME_PALETTE = stringPreferencesKey("theme_palette")
        val IS_DC_AUTO = booleanPreferencesKey("is_dc_auto")
        val DC1 = stringPreferencesKey("dc1")
        val DC2 = stringPreferencesKey("dc2")
        val DC3 = stringPreferencesKey("dc3")
        val DC4 = stringPreferencesKey("dc4")
        val PORT = stringPreferencesKey("port")
        val BIND_IP = stringPreferencesKey("bind_ip")
        val POOL_SIZE = intPreferencesKey("pool_size")
        val STICKY_ROUTING = booleanPreferencesKey("sticky_routing")
        val CFPROXY_ENABLED = booleanPreferencesKey("cfproxy_enabled")
        val CUSTOM_CF_DOMAIN_ENABLED = booleanPreferencesKey("custom_cf_domain_enabled")
        val CUSTOM_CF_DOMAIN = stringPreferencesKey("custom_cf_domain")
        val WORKER_DOMAINS = stringPreferencesKey("worker_domains")
        val BUFFER_KB = intPreferencesKey("buffer_kb")
        val CF_PLAIN_WS80 = booleanPreferencesKey("cf_plain_ws80")
        val CF_WS80_WIFI = booleanPreferencesKey("cf_ws80_wifi")
        val CF_WS80_WIFI_CONSENTED = booleanPreferencesKey("cf_ws80_wifi_consented")
        val CF_H2_MEDIA = booleanPreferencesKey("cf_h2_media")
        val AUTO_START_ON_BOOT = booleanPreferencesKey("auto_start_on_boot")
        val LOG_SHOW_DEBUG = booleanPreferencesKey("log_show_debug")
        val LOG_SHOW_INFO = booleanPreferencesKey("log_show_info")
        val LOG_SHOW_ERROR = booleanPreferencesKey("log_show_error")
        val LOG_SHOW_NULL = booleanPreferencesKey("log_show_null")
        val IS_EXPERIMENTAL_MODE = booleanPreferencesKey("is_experimental_mode")
        val UPDATE_LAST_CHECK_AT = longPreferencesKey("update_last_check_at")
        val UPDATE_LATEST_VERSION = stringPreferencesKey("update_latest_version")
        val UPDATE_STATUS = stringPreferencesKey("update_status")
        val UPDATE_LATEST_CODE = intPreferencesKey("update_latest_code")
        val UPDATE_RELEASE_URL = stringPreferencesKey("update_release_url")
        val UPDATE_CHECK_INTERVAL_HOURS = intPreferencesKey("update_check_interval_hours")
        val UPDATE_POSTPONE_UNTIL = longPreferencesKey("update_postpone_until")
        val UPDATE_POSTPONE_VERSION = stringPreferencesKey("update_postpone_version")
        val UPDATE_DIALOG_LAST_SHOWN_VERSION = stringPreferencesKey("update_dialog_last_shown_version")
        val UPDATE_DIALOG_LAST_SHOWN_AT = longPreferencesKey("update_dialog_last_shown_at")
        val UPDATE_DIALOG_LAST_ACTION_VERSION = stringPreferencesKey("update_dialog_last_action_version")
        val UPDATE_DIALOG_LAST_ACTION = stringPreferencesKey("update_dialog_last_action")
        val UPDATE_DIALOG_LAST_ACTION_AT = longPreferencesKey("update_dialog_last_action_at")
        val DIRECT_DC_DEFAULTS_MIGRATED = booleanPreferencesKey("direct_dc_defaults_migrated")
        val DIRECT_DC_DEFAULTS_V2_MIGRATED = booleanPreferencesKey("direct_dc_defaults_v2_migrated")
        val WS80_SUGGESTION_DISMISSED_UNTIL = longPreferencesKey("ws80_suggestion_dismissed_until")
        val WS80_SUGGESTION_NEVER = booleanPreferencesKey("ws80_suggestion_never")
        val DEVELOPER_MODE = booleanPreferencesKey("developer_mode")
    }

    internal val routeMode: Flow<RouteMode> = context.dataStore.data.map { RouteMode.read(it) }

    internal suspend fun saveRouteMode(mode: RouteMode) {
        context.dataStore.edit { it[RouteMode.key] = mode.name }
    }

    val isReady: Flow<Boolean> = context.dataStore.data.map { true }
    val isExperimentalMode: Flow<Boolean> = context.dataStore.data.map { it[Keys.IS_EXPERIMENTAL_MODE] ?: false }
    val themeMode: Flow<String> = context.dataStore.data.map { it[Keys.THEME_MODE] ?: "system" }
    val isDynamicColor: Flow<Boolean> = context.dataStore.data.map { it[Keys.IS_DYNAMIC_COLOR] ?: false }
    val themePalette: Flow<String> = context.dataStore.data.map { it[Keys.THEME_PALETTE] ?: DEFAULT_THEME_PALETTE }
    val isDcAuto: Flow<Boolean> = context.dataStore.data.map { it[Keys.IS_DC_AUTO] ?: true }
    val dc1: Flow<String> = context.dataStore.data.map { it[Keys.DC1] ?: "" }
    val dc2: Flow<String> = context.dataStore.data.map { it[Keys.DC2] ?: DEFAULT_DIRECT_DC2_IP }
    val dc3: Flow<String> = context.dataStore.data.map { it[Keys.DC3] ?: "" }
    val dc4: Flow<String> = context.dataStore.data.map { it[Keys.DC4] ?: DEFAULT_DIRECT_DC4_IP }
    val dc5: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc5")] ?: "" }
    val dc203: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc203")] ?: "" }
    val dc1m: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc1m")] ?: "" }
    val dc2m: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc2m")] ?: "" }
    val dc3m: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc3m")] ?: "" }
    val dc4m: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc4m")] ?: "" }
    val dc5m: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc5m")] ?: "" }
    val dc203m: Flow<String> = context.dataStore.data.map { it[stringPreferencesKey("dc203m")] ?: "" }
    internal class ListenerSettings(val host: String, val port: Int?, val secret: String) {
        fun link() = telegramProxyLink(host, port, secret)
    }

    internal suspend fun listenerSettings(): ListenerSettings {
        val snapshot = context.dataStore.data.first()
        return ListenerSettings(
            snapshot[Keys.BIND_IP] ?: "127.0.0.1",
            parseProxyPort(snapshot[Keys.PORT] ?: BuildConfig.DEFAULT_PROXY_PORT.toString()),
            secrets.read(snapshot)
        )
    }

    val port: Flow<String> = context.dataStore.data.map { it[Keys.PORT] ?: BuildConfig.DEFAULT_PROXY_PORT.toString() }
    val bindIp: Flow<String> = context.dataStore.data.map { it[Keys.BIND_IP] ?: "127.0.0.1" }
    val poolSize: Flow<Int> = context.dataStore.data.map { it[Keys.POOL_SIZE] ?: 4 }
    val stickyRouting: Flow<Boolean> = context.dataStore.data.map { it[Keys.STICKY_ROUTING] ?: true }
    val cfproxyEnabled: Flow<Boolean> = context.dataStore.data.map { it[Keys.CFPROXY_ENABLED] ?: true }
    val customCfDomainEnabled: Flow<Boolean> = context.dataStore.data.map { it[Keys.CUSTOM_CF_DOMAIN_ENABLED] ?: false }
    val customCfDomain: Flow<String> = context.dataStore.data.map { it[Keys.CUSTOM_CF_DOMAIN] ?: "" }
    val workerDomains: Flow<String> = context.dataStore.data.map { it[Keys.WORKER_DOMAINS] ?: "" }
    val bufferKb: Flow<Int> = context.dataStore.data.map { it[Keys.BUFFER_KB] ?: 256 }
    val cfPlainWs80: Flow<Boolean> = context.dataStore.data.map { it[Keys.CF_PLAIN_WS80] ?: false }
    val cfWs80Wifi: Flow<Boolean> = context.dataStore.data.map { it[Keys.CF_WS80_WIFI] ?: false }
    val cfWs80WifiConsented: Flow<Boolean> = context.dataStore.data.map { it[Keys.CF_WS80_WIFI_CONSENTED] ?: false }
    val cfH2Media: Flow<Boolean> = context.dataStore.data.map { it[Keys.CF_H2_MEDIA] ?: false }
    val autoStartOnBoot: Flow<Boolean> = context.dataStore.data.map { it[Keys.AUTO_START_ON_BOOT] ?: false }
    internal val secrets = ProxySecrets(context.dataStore)

    val logShowDebug: Flow<Boolean> = context.dataStore.data.map { it[Keys.LOG_SHOW_DEBUG] ?: false }
    val logShowInfo: Flow<Boolean> = context.dataStore.data.map { it[Keys.LOG_SHOW_INFO] ?: DEFAULT_LOG_SHOW_INFO }
    val logShowError: Flow<Boolean> = context.dataStore.data.map { it[Keys.LOG_SHOW_ERROR] ?: DEFAULT_LOG_SHOW_ERROR }
    val logShowNull: Flow<Boolean> = context.dataStore.data.map { it[Keys.LOG_SHOW_NULL] ?: false }
    internal val updateState: Flow<UpdateState> = context.dataStore.data.map { settings ->
        val result = UpdateCheckStatus.entries.firstOrNull { it.name == settings[Keys.UPDATE_STATUS] }
            ?: return@map UpdateState()
        val release = settings[Keys.UPDATE_LATEST_VERSION]?.let { tag ->
            settings[Keys.UPDATE_RELEASE_URL]?.let { url ->
                AppReleaseInfo(tag, url, RemoteVersionSource.Release, settings[Keys.UPDATE_LATEST_CODE])
            }
        }
        UpdateState(result, settings[Keys.UPDATE_LAST_CHECK_AT] ?: 0L, release)
    }
    val updateCheckIntervalHours: Flow<Int> = context.dataStore.data.map {
        it[Keys.UPDATE_CHECK_INTERVAL_HOURS] ?: DEFAULT_UPDATE_CHECK_INTERVAL_HOURS
    }
    val updatePostponeUntil: Flow<Long> = context.dataStore.data.map { it[Keys.UPDATE_POSTPONE_UNTIL] ?: 0L }
    val updatePostponeVersion: Flow<String> = context.dataStore.data.map { it[Keys.UPDATE_POSTPONE_VERSION] ?: "" }
    val updateDialogLastShownVersion: Flow<String> = context.dataStore.data.map { it[Keys.UPDATE_DIALOG_LAST_SHOWN_VERSION] ?: "" }
    val updateDialogLastShownAt: Flow<Long> = context.dataStore.data.map { it[Keys.UPDATE_DIALOG_LAST_SHOWN_AT] ?: 0L }
    val updateDialogLastActionVersion: Flow<String> = context.dataStore.data.map { it[Keys.UPDATE_DIALOG_LAST_ACTION_VERSION] ?: "" }
    val updateDialogLastAction: Flow<String> = context.dataStore.data.map { it[Keys.UPDATE_DIALOG_LAST_ACTION] ?: "" }
    val updateDialogLastActionAt: Flow<Long> = context.dataStore.data.map { it[Keys.UPDATE_DIALOG_LAST_ACTION_AT] ?: 0L }
    val ws80SuggestionDismissedUntil: Flow<Long> = context.dataStore.data.map { it[Keys.WS80_SUGGESTION_DISMISSED_UNTIL] ?: 0L }
    val ws80SuggestionNever: Flow<Boolean> = context.dataStore.data.map { it[Keys.WS80_SUGGESTION_NEVER] ?: false }
    val developerMode: Flow<Boolean> = context.dataStore.data.map { it[Keys.DEVELOPER_MODE] ?: false }

    suspend fun saveDeveloperMode(enabled: Boolean) {
        context.dataStore.edit { it[Keys.DEVELOPER_MODE] = enabled }
    }

    suspend fun dismissWs80SuggestionUntil(untilMs: Long) {
        context.dataStore.edit { it[Keys.WS80_SUGGESTION_DISMISSED_UNTIL] = untilMs }
    }

    suspend fun setWs80SuggestionNever(never: Boolean) {
        context.dataStore.edit { it[Keys.WS80_SUGGESTION_NEVER] = never }
    }

    suspend fun saveStickyRouting(enabled: Boolean) {
        context.dataStore.edit { it[Keys.STICKY_ROUTING] = enabled }
    }

    suspend fun saveThemeMode(mode: String) {
        context.dataStore.edit { it[Keys.THEME_MODE] = mode }
    }

    suspend fun saveDynamicColor(enabled: Boolean) {
        context.dataStore.edit { it[Keys.IS_DYNAMIC_COLOR] = enabled }
    }

    suspend fun saveThemePalette(palette: String) {
        context.dataStore.edit {
            it[Keys.THEME_PALETTE] = palette
            it[Keys.IS_DYNAMIC_COLOR] = false
        }
    }

    suspend fun saveLogFilters(debug: Boolean, info: Boolean, error: Boolean, isNull: Boolean) {
        context.dataStore.edit {
            it[Keys.LOG_SHOW_DEBUG] = debug
            it[Keys.LOG_SHOW_INFO] = info
            it[Keys.LOG_SHOW_ERROR] = error
            it[Keys.LOG_SHOW_NULL] = isNull
        }
    }

    internal suspend fun saveUpdateState(state: UpdateState) {
        context.dataStore.edit {
            it[Keys.UPDATE_LAST_CHECK_AT] = state.checkedAt
            it[Keys.UPDATE_STATUS] = state.status.name
            it.remove(Keys.UPDATE_LATEST_VERSION)
            it.remove(Keys.UPDATE_LATEST_CODE)
            it.remove(Keys.UPDATE_RELEASE_URL)
            state.release?.let { release ->
                it[Keys.UPDATE_LATEST_VERSION] = release.versionTag
                it[Keys.UPDATE_RELEASE_URL] = release.releaseUrl
                release.versionCode?.let { code -> it[Keys.UPDATE_LATEST_CODE] = code }
            }
        }
    }

    suspend fun saveUpdateCheckIntervalHours(hours: Int) {
        context.dataStore.edit { it[Keys.UPDATE_CHECK_INTERVAL_HOURS] = hours }
    }

    suspend fun saveAutoStartOnBoot(enabled: Boolean) {
        context.dataStore.edit { it[Keys.AUTO_START_ON_BOOT] = enabled }
    }

    suspend fun saveUpdatePostpone(version: String, until: Long) {
        context.dataStore.edit {
            it[Keys.UPDATE_POSTPONE_VERSION] = version
            it[Keys.UPDATE_POSTPONE_UNTIL] = until
        }
    }

    suspend fun saveUpdateDialogShown(version: String, shownAt: Long) {
        context.dataStore.edit {
            it[Keys.UPDATE_DIALOG_LAST_SHOWN_VERSION] = version
            it[Keys.UPDATE_DIALOG_LAST_SHOWN_AT] = shownAt
        }
    }

    suspend fun saveUpdateDialogAction(version: String, action: String, actedAt: Long) {
        context.dataStore.edit {
            it[Keys.UPDATE_DIALOG_LAST_ACTION_VERSION] = version
            it[Keys.UPDATE_DIALOG_LAST_ACTION] = action
            it[Keys.UPDATE_DIALOG_LAST_ACTION_AT] = actedAt
        }
    }

    suspend fun migrateLegacyDefaults() {
        context.dataStore.edit {
            if (it[RouteMode.key] == null) it[RouteMode.key] = RouteMode.read(it).name
            if (it[Keys.DIRECT_DC_DEFAULTS_V2_MIGRATED] == true) return@edit

            val dc2 = it[Keys.DC2].orEmpty().trim()
            if (dc2.isBlank() || dc2 == LEGACY_DIRECT_DC_IP) {
                it[Keys.DC2] = DEFAULT_DIRECT_DC2_IP
            }

            val dc4 = it[Keys.DC4].orEmpty().trim()
            if (dc4.isBlank() || dc4 == LEGACY_DIRECT_DC_IP) {
                it[Keys.DC4] = DEFAULT_DIRECT_DC4_IP
            }

            it[Keys.DIRECT_DC_DEFAULTS_MIGRATED] = true
            it[Keys.DIRECT_DC_DEFAULTS_V2_MIGRATED] = true
        }
    }

    suspend fun saveCfWs80WifiConsented(consented: Boolean) {
        context.dataStore.edit { it[Keys.CF_WS80_WIFI_CONSENTED] = consented }
    }

    suspend fun saveAll(isDcAuto: Boolean, dc1: String, dc2: String, dc3: String, dc4: String, dc5: String, dc203: String,
                        dc1m: String, dc2m: String, dc3m: String, dc4m: String, dc5m: String, dc203m: String,
                        isExperimental: Boolean, bindIp: String, port: String, poolSize: Int,
                        cfproxyEnabled: Boolean, customCfDomainEnabled: Boolean, customCfDomain: String,
                        bufferKb: Int, workerDomains: String, cfPlainWs80: Boolean,
                        cfWs80Wifi: Boolean = false, cfH2Media: Boolean = false) {
        context.dataStore.edit {
            it[Keys.IS_DC_AUTO] = isDcAuto
            it[Keys.DC1] = dc1
            it[Keys.DC2] = dc2
            it[Keys.DC3] = dc3
            it[Keys.DC4] = dc4
            it[stringPreferencesKey("dc5")] = dc5
            it[stringPreferencesKey("dc203")] = dc203
            it[stringPreferencesKey("dc1m")] = dc1m
            it[stringPreferencesKey("dc2m")] = dc2m
            it[stringPreferencesKey("dc3m")] = dc3m
            it[stringPreferencesKey("dc4m")] = dc4m
            it[stringPreferencesKey("dc5m")] = dc5m
            it[stringPreferencesKey("dc203m")] = dc203m
            it[Keys.IS_EXPERIMENTAL_MODE] = isExperimental
            if (validBindIp(bindIp)) it[Keys.BIND_IP] = bindIp
            if (parseProxyPort(port) != null) it[Keys.PORT] = port
            it[Keys.POOL_SIZE] = poolSize
            it[Keys.CFPROXY_ENABLED] = cfproxyEnabled
            it[Keys.CUSTOM_CF_DOMAIN_ENABLED] = customCfDomainEnabled
            it[Keys.CUSTOM_CF_DOMAIN] = customCfDomain
            it[Keys.WORKER_DOMAINS] = workerDomains
            it[Keys.BUFFER_KB] = bufferKb
            it[Keys.CF_PLAIN_WS80] = cfPlainWs80
            it[Keys.CF_WS80_WIFI] = cfWs80Wifi
            it[Keys.CF_H2_MEDIA] = cfH2Media
        }
    }
}
