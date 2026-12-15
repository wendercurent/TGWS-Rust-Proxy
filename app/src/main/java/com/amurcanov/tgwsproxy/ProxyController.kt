package com.amurcanov.tgwsproxy

import android.content.Context
import android.content.Intent
import android.widget.Toast
import androidx.core.content.ContextCompat
import kotlinx.coroutines.flow.first

object ProxyController {
    suspend fun startFromSavedSettings(
        context: Context,
        showInvalidPortToast: Boolean = false,
        fromBoot: Boolean = false
    ): Boolean {
        if (!LifecyclePreferences.awaitPending()) return false
        val settingsStore = SettingsStore(context)
        settingsStore.migrateLegacyDefaults()
        settingsStore.secrets.getOrCreate()
        val listener = settingsStore.listenerSettings()
        val port = listener.port
        val bindIp = listener.host
        if (port == null || !validBindIp(bindIp)) {
            if (showInvalidPortToast) {
                Toast.makeText(context, if (port == null) R.string.invalid_port else R.string.invalid_bind_ip, Toast.LENGTH_SHORT).show()
            }
            ProxyTileSync.requestSync(context)
            return false
        }

        val isExperimental = settingsStore.isExperimentalMode.first()
        val manual = settingsStore.routeMode.first() == RouteMode.MANUAL
        val isDcAuto = !manual || settingsStore.isDcAuto.first()
        val poolSize = settingsStore.poolSize.first()
        val bufferKb = settingsStore.bufferKb.first()
        val cfPlainWs80 = settingsStore.cfPlainWs80.first()
        val cfWs80Wifi = settingsStore.cfWs80Wifi.first()
        val cfH2Media = settingsStore.cfH2Media.first()
        val workerDomains = settingsStore.workerDomains.first().trim()
        val cfEnabled = settingsStore.cfproxyEnabled.first()
        val customCfDomainEnabled = settingsStore.customCfDomainEnabled.first()
        val customCfDomain = settingsStore.customCfDomain.first().trim()
        val secretKey = listener.secret

        val parsedIps = buildList {
            if (!isDcAuto) {
                appendDc(1, settingsStore.dc1.first())
                appendDc(2, settingsStore.dc2.first())
                appendDc(3, settingsStore.dc3.first())
                appendDc(4, settingsStore.dc4.first())

                if (isExperimental) {
                    appendDc(5, settingsStore.dc5.first())
                    appendDc(203, settingsStore.dc203.first())
                    appendDc(-1, settingsStore.dc1m.first())
                    appendDc(-2, settingsStore.dc2m.first())
                    appendDc(-3, settingsStore.dc3m.first())
                    appendDc(-4, settingsStore.dc4m.first())
                    appendDc(-5, settingsStore.dc5m.first())
                    appendDc(-203, settingsStore.dc203m.first())
                }
            }
        }.joinToString(",")

        ContextCompat.startForegroundService(
            context,
            Intent(context, ProxyService::class.java).apply {
                action = ProxyService.ACTION_START
                putExtra(ProxyService.EXTRA_FROM_BOOT, fromBoot)
                putExtra(ProxyService.EXTRA_BIND_IP, bindIp)
                putExtra(ProxyService.EXTRA_PORT, port)
                putExtra(ProxyService.EXTRA_IPS, parsedIps)
                putExtra(ProxyService.EXTRA_POOL_SIZE, poolSize)
                putExtra(ProxyService.EXTRA_BUFFER_KB, bufferKb)
                putExtra(ProxyService.EXTRA_CF_PLAIN_WS80, cfPlainWs80)
                putExtra(ProxyService.EXTRA_CF_WS80_WIFI, cfWs80Wifi)
                putExtra(ProxyService.EXTRA_CF_H2_MEDIA, cfH2Media)
                putExtra(ProxyService.EXTRA_WORKER_DOMAINS, workerDomains)
                putExtra(ProxyService.EXTRA_CFPROXY_ENABLED, cfEnabled)
                putExtra(ProxyService.EXTRA_CFPROXY_PRIORITY, true)
                putExtra(
                    ProxyService.EXTRA_CFPROXY_DOMAIN,
                    if (manual && customCfDomainEnabled && cfEnabled) customCfDomain else ""
                )
                putExtra(ProxyService.EXTRA_SECRET_KEY, secretKey)
            }
        )
        ProxyTileSync.requestSync(context)
        return true
    }

    fun stop(context: Context) {
        context.startService(
            Intent(context, ProxyService::class.java).apply {
                action = ProxyService.ACTION_STOP
            }
        )
        ProxyTileSync.requestSync(context)
    }

    private fun MutableList<String>.appendDc(dc: Int, value: String) {
        val ip = value.trim()
        if (ip.isNotBlank()) {
            add("$dc:$ip")
        }
    }

}
